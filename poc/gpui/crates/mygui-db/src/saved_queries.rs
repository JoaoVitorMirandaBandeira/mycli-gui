//! Consultas em arquivos SQL, relativas a uma raiz escolhida pelo chamador.
//! Links simbólicos são recusados, inclusive os internos, para evitar ciclos e destinos ambíguos.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

static GRAVACAO: Mutex<()> = Mutex::new(());

pub const PROFUNDIDADE_MAXIMA: usize = 8;
pub const ARQUIVOS_MAXIMOS: usize = 5000;
pub const BYTES_MAXIMOS: u64 = 8 * 1024 * 1024;
/// A lista lê só o começo de cada arquivo: a primeira linha traz os metadados.
const CABECALHO_MAXIMO: u64 = 4096;
const PREFIXO_METADADOS: &str = "-- my-gui:";
const BOM: &[u8] = "\u{feff}".as_bytes();

#[derive(Debug, thiserror::Error)]
pub enum Erro {
    #[error("Caminho inválido: use nomes relativos, sem .., ocultos ou nomes reservados do Windows")]
    CaminhoInvalido,
    #[error("Links simbólicos não são permitidos dentro da raiz")]
    LinkSimbolico,
    #[error("A operação exige um arquivo .sql regular ou uma pasta vazia")]
    TipoInvalido,
    #[error("O destino já existe")]
    JaExiste,
    #[error("O arquivo mudou no disco desde a leitura; leia novamente antes de salvar")]
    Conflito,
    #[error("O arquivo não é UTF-8; nenhuma alteração foi gravada")]
    Codificacao,
    #[error("O arquivo excede o limite de 8 MB")]
    Tamanho,
    #[error("Metadados inválidos: use somente conexao e banco, com letras, números, _ . - ou $")]
    Metadados,
    #[error("Falha no sistema de arquivos: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consulta {
    pub nome: String,
    pub pasta: PathBuf,
    pub conexao: Option<String>,
    pub banco: Option<String>,
    pub data: SystemTime,
}

#[derive(Debug)]
pub struct Aviso {
    pub caminho: PathBuf,
    pub mensagem: String,
}

#[derive(Debug, Default)]
pub struct Lista {
    pub consultas: Vec<Consulta>,
    /// Todas as pastas visitadas, vazias inclusive, relativas à raiz e em ordem.
    pub pastas: Vec<PathBuf>,
    pub avisos: Vec<Aviso>,
}

/// A versão original é privada: só uma leitura deste módulo autoriza sobrescrever.
#[derive(Debug, Clone)]
pub struct Documento {
    pub sql: String,
    pub conexao: Option<String>,
    pub banco: Option<String>,
    caminho: PathBuf,
    original: String,
}

impl Documento {
    /// Caminho absoluto do arquivo, dentro da raiz em que foi lido.
    pub fn caminho(&self) -> &Path {
        &self.caminho
    }

    /// Aponta o documento para o novo caminho depois de um `mover` feito pelo próprio app. A
    /// versão original continua sendo a base da comparação: o conteúdo no disco não mudou.
    pub fn apontar(&mut self, caminho: PathBuf) {
        self.caminho = caminho;
    }
}

pub struct ConsultasSalvas {
    raiz: PathBuf,
}

impl ConsultasSalvas {
    /// A raiz deve existir. Seu caminho canônico é fixado na abertura.
    pub fn abrir(raiz: &Path) -> Result<Self, Erro> {
        let raiz = raiz.canonicalize()?;
        if !raiz.is_dir() {
            return Err(Erro::TipoInvalido);
        }
        Ok(Self { raiz })
    }

    /// Raiz canônica: é o prefixo que os caminhos devolvidos por `ler` e `criar` sempre têm.
    pub fn raiz(&self) -> &Path {
        &self.raiz
    }

    pub fn listar(&self) -> Result<Lista, Erro> {
        let mut lista = Lista::default();
        let mut encontrados = 0;
        self.visitar(Path::new(""), 0, &mut encontrados, &mut lista)?;
        lista.consultas.sort_by(|a, b| (&a.pasta, &a.nome).cmp(&(&b.pasta, &b.nome)));
        lista.pastas.sort();
        Ok(lista)
    }

    fn visitar(&self, pasta: &Path, nivel: usize, encontrados: &mut usize, lista: &mut Lista) -> Result<bool, Erro> {
        if !pasta.as_os_str().is_empty() {
            self.caminho(pasta)?;
        }
        let mut entradas = fs::read_dir(self.raiz.join(pasta))?.collect::<Result<Vec<_>, _>>()?;
        entradas.sort_by_key(|e| e.file_name());
        for entrada in entradas {
            if entrada.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let relativo = pasta.join(entrada.file_name());
            let resultado = (|| {
                let tipo = entrada.file_type()?;
                if tipo.is_file() {
                    if !eh_sql(&relativo) {
                        return Ok(true);
                    }
                    if *encontrados == ARQUIVOS_MAXIMOS {
                        aviso(lista, &relativo, "Limite de 5000 arquivos SQL atingido");
                        return Ok(false);
                    }
                    *encontrados += 1;
                }
                let caminho = self.caminho(&relativo)?;
                if tipo.is_dir() {
                    if nivel == PROFUNDIDADE_MAXIMA {
                        aviso(lista, &relativo, "Limite de profundidade (8) atingido");
                    } else {
                        lista.pastas.push(relativo.clone());
                        if !self.visitar(&relativo, nivel + 1, encontrados, lista)? {
                            return Ok(false);
                        }
                    }
                } else if eh_sql(&relativo) && tipo.is_file() {
                    let (conexao, banco) = self.ler_cabecalho(&relativo)?;
                    lista.consultas.push(Consulta {
                        nome: entrada.file_name().to_string_lossy().into_owned(),
                        pasta: pasta.to_owned(),
                        conexao,
                        banco,
                        data: fs::metadata(caminho)?.modified()?,
                    });
                }
                Ok::<_, Erro>(true)
            })();
            match resultado {
                Ok(false) => return Ok(false),
                Err(e) => aviso(lista, &relativo, &e.to_string()),
                Ok(true) => {}
            }
        }
        Ok(true)
    }

    pub fn ler(&self, relativo: &Path) -> Result<Documento, Erro> {
        let caminho = self.arquivo(relativo)?;
        let original = ler_texto(&caminho)?;
        let texto = original.strip_prefix('\u{feff}').unwrap_or(&original);
        let (conexao, banco, sql) = separar(texto)?;
        Ok(Documento { sql: sql.into(), conexao, banco, caminho, original })
    }

    /// Conexão e banco da primeira linha, lendo no máximo `CABECALHO_MAXIMO` bytes. O resto do
    /// arquivo não é validado aqui: abrir a consulta é que confere a codificação inteira.
    fn ler_cabecalho(&self, relativo: &Path) -> Result<(Option<String>, Option<String>), Erro> {
        let arquivo = File::open(self.arquivo(relativo)?)?;
        let tamanho = arquivo.metadata()?.len();
        if tamanho > BYTES_MAXIMOS {
            return Err(Erro::Tamanho);
        }
        let mut bytes = Vec::new();
        arquivo.take(CABECALHO_MAXIMO).read_to_end(&mut bytes)?;
        let (linha, cortada) = match bytes.iter().position(|&b| b == b'\n') {
            Some(fim) => (&bytes[..fim], false),
            None => (&bytes[..], tamanho > CABECALHO_MAXIMO),
        };
        let linha = linha.strip_prefix(BOM).unwrap_or(linha);
        let texto = match std::str::from_utf8(linha) {
            Ok(texto) => texto,
            // um caractere cortado pelo limite de leitura não é erro; qualquer outro byte inválido é
            Err(e) if cortada && e.error_len().is_none() => {
                std::str::from_utf8(&linha[..e.valid_up_to()]).map_err(|_| Erro::Codificacao)?
            }
            Err(_) => return Err(Erro::Codificacao),
        };
        // uma linha de metadados maior que o limite não pode ser interpretada pela metade
        if cortada && texto.starts_with(PREFIXO_METADADOS) {
            return Err(Erro::Metadados);
        }
        let (conexao, banco, _) = separar(texto)?;
        Ok((conexao, banco))
    }

    pub fn criar(
        &self,
        relativo: &Path,
        sql: &str,
        conexao: Option<&str>,
        banco: Option<&str>,
    ) -> Result<Documento, Erro> {
        let caminho = self.caminho(relativo)?;
        if !eh_sql(relativo) {
            return Err(Erro::TipoInvalido);
        }
        let texto = montar(sql, conexao, banco, sql.contains("\r\n"), sql.starts_with('\u{feff}'))?;
        gravar(&caminho, &texto, None)?;
        self.ler(relativo)
    }

    /// Atualize sql/conexao/banco no documento e use o retorno como a próxima versão.
    /// A comparação ocorre imediatamente antes da troca atômica do arquivo.
    pub fn salvar(&self, documento: &Documento) -> Result<Documento, Erro> {
        let relativo = documento.caminho.strip_prefix(&self.raiz).map_err(|_| Erro::CaminhoInvalido)?;
        let caminho = self.caminho(relativo)?;
        let texto = montar(
            &documento.sql,
            documento.conexao.as_deref(),
            documento.banco.as_deref(),
            documento.original.contains("\r\n"),
            documento.original.starts_with('\u{feff}'),
        )?;
        let sem_bom = documento.original.strip_prefix('\u{feff}').unwrap_or(&documento.original);
        let (conexao, banco, sql) = separar(sem_bom)?;
        let texto = if sql == documento.sql && conexao == documento.conexao && banco == documento.banco {
            &documento.original
        } else {
            &texto
        };
        gravar(&caminho, texto, Some(&documento.original))?;
        self.ler(relativo)
    }

    pub fn criar_pasta(&self, relativo: &Path) -> Result<(), Erro> {
        fs::create_dir(self.caminho(relativo)?).map_err(destino)?;
        Ok(())
    }

    /// Renomeia ou move um arquivo SQL; a pasta de destino deve existir. Nunca sobrescreve: se o
    /// destino existe, nada muda. Sem hard link (FAT, exFAT), copia antes de remover a origem;
    /// uma falha antes da remoção deixa o arquivo original no lugar.
    pub fn mover(&self, origem: &Path, destino_relativo: &Path) -> Result<(), Erro> {
        let origem = self.arquivo(origem)?;
        let destino_path = self.caminho(destino_relativo)?;
        if !eh_sql(destino_relativo) {
            return Err(Erro::TipoInvalido);
        }
        let _guarda = GRAVACAO.lock().map_err(|_| io::Error::other("Bloqueio de gravação indisponível"))?;
        publicar_novo(&origem, &destino_path)?;
        fs::remove_file(origem)?;
        Ok(())
    }

    /// Remove somente um SQL regular ou uma pasta vazia, nunca recursivamente.
    pub fn apagar(&self, relativo: &Path) -> Result<(), Erro> {
        let caminho = self.caminho(relativo)?;
        if fs::symlink_metadata(&caminho)?.is_dir() {
            fs::remove_dir(caminho)?;
        } else {
            fs::remove_file(self.arquivo(relativo)?)?;
        }
        Ok(())
    }

    fn arquivo(&self, relativo: &Path) -> Result<PathBuf, Erro> {
        let caminho = self.caminho(relativo)?;
        if !eh_sql(relativo) || !fs::symlink_metadata(&caminho)?.is_file() {
            return Err(Erro::TipoInvalido);
        }
        Ok(caminho)
    }

    fn caminho(&self, relativo: &Path) -> Result<PathBuf, Erro> {
        validar(relativo)?;
        if fs::symlink_metadata(&self.raiz)?.file_type().is_symlink() {
            return Err(Erro::LinkSimbolico);
        }
        let mut caminho = self.raiz.clone();
        for componente in relativo.components() {
            caminho.push(componente);
            match fs::symlink_metadata(&caminho) {
                Ok(m) if m.file_type().is_symlink() => return Err(Erro::LinkSimbolico),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(caminho)
    }
}

fn aviso(lista: &mut Lista, caminho: &Path, mensagem: &str) {
    lista.avisos.push(Aviso { caminho: caminho.into(), mensagem: mensagem.into() });
}

fn eh_sql(caminho: &Path) -> bool {
    caminho.extension().is_some_and(|e| e.eq_ignore_ascii_case("sql"))
}

fn validar(caminho: &Path) -> Result<(), Erro> {
    if caminho.as_os_str().is_empty() {
        return Err(Erro::CaminhoInvalido);
    }
    for componente in caminho.components() {
        let Component::Normal(nome) = componente else { return Err(Erro::CaminhoInvalido) };
        let nome = nome.to_str().ok_or(Erro::CaminhoInvalido)?;
        let base = nome.split('.').next().unwrap_or("").trim_end().to_uppercase();
        let reservado = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || ["COM", "LPT"].iter().any(|prefixo| {
                base.strip_prefix(prefixo)
                    .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
            });
        if nome.starts_with('.')
            || nome.ends_with(['.', ' '])
            || reservado
            || nome.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        {
            return Err(Erro::CaminhoInvalido);
        }
    }
    // components normaliza `a/./b`; rejeite também a grafia original.
    if caminho.to_str().is_some_and(|s| s.split(['/', '\\']).any(|p| p == "." || p == "..")) {
        return Err(Erro::CaminhoInvalido);
    }
    Ok(())
}

fn ler_texto(caminho: &Path) -> Result<String, Erro> {
    let arquivo = File::open(caminho)?;
    if !arquivo.metadata()?.is_file() {
        return Err(Erro::TipoInvalido);
    }
    let mut bytes = Vec::new();
    arquivo.take(BYTES_MAXIMOS + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > BYTES_MAXIMOS {
        return Err(Erro::Tamanho);
    }
    String::from_utf8(bytes).map_err(|_| Erro::Codificacao)
}

fn valor(valor: &str) -> Result<(), Erro> {
    if valor.is_empty() || !valor.chars().all(|c| c.is_alphanumeric() || "_.-$".contains(c)) {
        return Err(Erro::Metadados);
    }
    Ok(())
}

fn separar(texto: &str) -> Result<(Option<String>, Option<String>, &str), Erro> {
    let (primeira, resto) = texto.split_once('\n').unwrap_or((texto, ""));
    let Some(meta) = primeira.trim_end_matches('\r').strip_prefix("-- my-gui:") else {
        return Ok((None, None, texto));
    };
    let (mut conexao, mut banco) = (None, None);
    for item in meta.split_whitespace() {
        let (chave, v) = item.split_once('=').ok_or(Erro::Metadados)?;
        valor(v)?;
        let campo = match chave {
            "conexao" => &mut conexao,
            "banco" => &mut banco,
            _ => return Err(Erro::Metadados),
        };
        if campo.replace(v.into()).is_some() {
            return Err(Erro::Metadados);
        }
    }
    Ok((conexao, banco, resto))
}

fn montar(sql: &str, conexao: Option<&str>, banco: Option<&str>, crlf: bool, bom: bool) -> Result<String, Erro> {
    if sql.trim_start_matches('\u{feff}').starts_with("-- my-gui:") {
        return Err(Erro::Metadados);
    }
    let mut texto = if bom { "\u{feff}".into() } else { String::new() };
    let eol = if crlf { "\r\n" } else { "\n" };
    if conexao.is_some() || banco.is_some() {
        texto.push_str("-- my-gui:");
        for (chave, v) in [("conexao", conexao), ("banco", banco)] {
            if let Some(v) = v {
                valor(v)?;
                texto.push_str(&format!(" {chave}={v}"));
            }
        }
        texto.push_str(eol);
    }
    texto.push_str(&sql.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\n', eol));
    if texto.len() as u64 > BYTES_MAXIMOS {
        return Err(Erro::Tamanho);
    }
    Ok(texto)
}

fn destino(erro: io::Error) -> Erro {
    if erro.kind() == io::ErrorKind::AlreadyExists { Erro::JaExiste } else { Erro::Io(erro) }
}

/// Põe `origem` em `destino` sem sobrescrever. Com hard link é uma operação só; sem ele (FAT,
/// exFAT), cai na cópia. Quem chama só remove a origem depois de Ok.
fn publicar_novo(origem: &Path, destino_path: &Path) -> Result<(), Erro> {
    match fs::hard_link(origem, destino_path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(Erro::JaExiste),
        Err(_) => copiar_novo(origem, destino_path),
    }
}

fn copiar_novo(origem: &Path, destino_path: &Path) -> Result<(), Erro> {
    let mut entrada = File::open(origem)?;
    let mut saida = OpenOptions::new().write(true).create_new(true).open(destino_path).map_err(destino)?;
    let copia = (|| -> io::Result<()> {
        io::copy(&mut entrada, &mut saida)?;
        // só troca a permissão se ela difere da do destino: em FAT/exFAT o modo é fixo e a troca
        // dá EPERM mesmo sem mudança. Se a troca falhar, o conteúdo já está no destino e vale.
        let desejada = entrada.metadata()?.permissions();
        if saida.metadata()?.permissions() != desejada {
            let _ = saida.set_permissions(desejada);
        }
        saida.sync_all()
    })();
    if let Err(e) = copia {
        // o destino foi criado agora mesmo por esta função: removê-lo não apaga nada do usuário
        let _ = fs::remove_file(destino_path);
        return Err(e.into());
    }
    Ok(())
}

/// Diz se um metadado (`conexao` ou `banco`) é aceito no formato. Para a interface avisar antes.
pub fn valor_valido(valor_proposto: &str) -> bool {
    valor(valor_proposto).is_ok()
}

/// O SQL de um arquivo sem a linha de escopo (`-- my-gui:`). "Abrir consulta SQL…" usa isto:
/// o cabeçalho do gráfico, se houver, fica no texto, logo abaixo da linha de escopo que sai.
pub fn corpo_do_arquivo(texto: &str) -> &str {
    let texto = texto.strip_prefix('\u{feff}').unwrap_or(texto);
    separar(texto).map_or(texto, |(_, _, sql)| sql)
}

fn gravar(caminho: &Path, texto: &str, original: Option<&str>) -> Result<(), Erro> {
    let _guarda = GRAVACAO.lock().map_err(|_| io::Error::other("Bloqueio de gravação indisponível"))?;
    let pasta = caminho.parent().ok_or(Erro::CaminhoInvalido)?;
    let mut temporario = tempfile::NamedTempFile::new_in(pasta)?;
    temporario.write_all(texto.as_bytes())?;
    temporario.as_file().sync_all()?;
    if let Some(original) = original {
        match ler_texto(caminho) {
            Ok(atual) if atual == original => {}
            Err(Erro::Io(e)) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => return Err(Erro::Conflito),
        }
        // o rename troca o inode: o temporário (0600) recebe a permissão do arquivo atual
        let atual = fs::metadata(caminho)?.permissions();
        if temporario.as_file().metadata()?.permissions() != atual {
            temporario.as_file().set_permissions(atual)?;
        }
        // shortcut: comparação e rename não são CAS; usar API transacional se houver escritores simultâneos.
        temporario.persist(caminho).map_err(|e| Erro::Io(e.error))?;
    } else {
        let temporario = temporario.into_temp_path();
        publicar_novo(temporario.as_ref(), caminho)?;
    }
    if let Ok(d) = File::open(pasta) {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ambiente() -> (tempfile::TempDir, ConsultasSalvas) {
        let dir = tempfile::tempdir().unwrap();
        let consultas = ConsultasSalvas::abrir(dir.path()).unwrap();
        (dir, consultas)
    }

    #[test]
    fn ciclo_completo_e_globais() {
        let (dir, consultas) = ambiente();
        consultas.criar_pasta(Path::new("relatorios")).unwrap();
        let p = Path::new("relatorios/vendas.sql");
        let mut doc = consultas.criar(p, "select 1;\n", Some("loja"), Some("vendas")).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(p)).unwrap(),
            "-- my-gui: conexao=loja banco=vendas\nselect 1;\n"
        );
        assert_eq!(doc.sql, "select 1;\n");
        doc.sql = "select 2;\n".into();
        let mut doc = consultas.salvar(&doc).unwrap();
        assert_eq!(doc.conexao.as_deref(), Some("loja"));
        doc.conexao = None;
        doc.banco = None;
        consultas.salvar(&doc).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join(p)).unwrap(), "select 2;\n");
        consultas.mover(p, Path::new("global.sql")).unwrap();
        consultas.mover(Path::new("global.sql"), Path::new("renomeada.sql")).unwrap();
        assert!(!dir.path().join(p).exists());
        consultas.apagar(Path::new("relatorios")).unwrap();
        consultas.apagar(Path::new("renomeada.sql")).unwrap();
        assert!(consultas.listar().unwrap().consultas.is_empty());
    }

    #[test]
    fn lista_estavel_recursiva_com_metadados_e_data() {
        let (dir, consultas) = ambiente();
        fs::create_dir(dir.path().join("pasta")).unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        for (p, conteudo) in [
            ("z.sql", "select 1"),
            ("a.SQL", "select 2"),
            ("pasta/b.sql", "-- my-gui: banco=vendas\nselect 3"),
            (".git/ignorar.sql", ""),
            (".oculto.sql", ""),
            ("texto.txt", ""),
        ] {
            fs::write(dir.path().join(p), conteudo).unwrap();
        }
        let lista = consultas.listar().unwrap();
        assert!(lista.avisos.is_empty());
        assert_eq!(lista.consultas.iter().map(|c| c.nome.as_str()).collect::<Vec<_>>(), ["a.SQL", "z.sql", "b.sql"]);
        assert_eq!(lista.consultas[2].pasta, Path::new("pasta"));
        assert_eq!(lista.consultas[2].banco.as_deref(), Some("vendas"));
        assert!(lista.consultas[0].conexao.is_none());
        assert_eq!(lista.consultas[0].data, fs::metadata(dir.path().join("a.SQL")).unwrap().modified().unwrap());
    }

    #[test]
    fn conflitos_e_destinos_existentes_nao_perdem_dados() {
        let (dir, consultas) = ambiente();
        let p = Path::new("a.sql");
        let mut doc = consultas.criar(p, "select 1", None, None).unwrap();
        assert!(matches!(consultas.criar(p, "select 9", None, None), Err(Erro::JaExiste)));
        consultas.criar(Path::new("b.sql"), "select 2", None, None).unwrap();
        assert!(matches!(consultas.mover(p, Path::new("b.sql")), Err(Erro::JaExiste)));
        assert_eq!(consultas.ler(Path::new("b.sql")).unwrap().sql, "select 2");
        fs::write(dir.path().join(p), "select 3").unwrap();
        doc.sql = "select 4".into();
        assert!(matches!(consultas.salvar(&doc), Err(Erro::Conflito)));
        assert_eq!(fs::read_to_string(dir.path().join(p)).unwrap(), "select 3");
        fs::remove_file(dir.path().join(p)).unwrap();
        assert!(matches!(consultas.salvar(&doc), Err(Erro::Conflito)));
        assert!(!dir.path().join(p).exists());
        consultas.criar_pasta(Path::new("pasta")).unwrap();
        assert!(matches!(consultas.criar_pasta(Path::new("pasta")), Err(Erro::JaExiste)));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn duas_gravacoes_simultaneas_detectam_conflito() {
        use std::sync::{Arc, Barrier};
        let (_dir, consultas) = ambiente();
        let p = Path::new("a.sql");
        consultas.criar(p, "select 1", None, None).unwrap();
        let documentos = [consultas.ler(p).unwrap(), consultas.ler(p).unwrap()];
        let consultas = Arc::new(consultas);
        let barreira = Arc::new(Barrier::new(2));
        let tarefas = documentos
            .into_iter()
            .enumerate()
            .map(|(i, mut doc)| {
                let consultas = Arc::clone(&consultas);
                let barreira = Arc::clone(&barreira);
                std::thread::spawn(move || {
                    doc.sql = format!("select {}", i + 2);
                    barreira.wait();
                    consultas.salvar(&doc)
                })
            })
            .collect::<Vec<_>>();
        let resultados = tarefas.into_iter().map(|t| t.join().unwrap()).collect::<Vec<_>>();
        assert_eq!(resultados.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(resultados.iter().filter(|r| matches!(r, Err(Erro::Conflito))).count(), 1);
    }

    #[test]
    fn exclusao_nunca_recursiva_nem_de_outros_tipos() {
        let (dir, consultas) = ambiente();
        fs::create_dir(dir.path().join("pasta")).unwrap();
        fs::write(dir.path().join("pasta/a.sql"), "select 1").unwrap();
        fs::write(dir.path().join("nota.txt"), "sintetico").unwrap();
        assert!(consultas.apagar(Path::new("pasta")).is_err());
        assert!(matches!(consultas.apagar(Path::new("nota.txt")), Err(Erro::TipoInvalido)));
        assert!(matches!(consultas.ler(Path::new("nota.txt")), Err(Erro::TipoInvalido)));
        assert!(matches!(consultas.criar(Path::new("novo.txt"), "", None, None), Err(Erro::TipoInvalido)));
        assert!(dir.path().join("pasta/a.sql").exists());
    }

    #[test]
    fn caminhos_invalidos_em_todas_as_operacoes() {
        let (_dir, consultas) = ambiente();
        for nome in [
            "",
            "..",
            "../fora.sql",
            "/fora.sql",
            "a/../fora.sql",
            "a/./b.sql",
            ".git/a.sql",
            "CON.sql",
            "con.txt.sql",
            "LPT1.sql",
            "COM².sql",
            "aux.sql",
            "a?.sql",
            "a:sql",
            "a\\b.sql",
            "fim. ",
            "a\u{0}.sql",
        ] {
            let p = Path::new(nome);
            assert!(matches!(consultas.criar(p, "", None, None), Err(Erro::CaminhoInvalido)), "{nome:?}");
            assert!(consultas.ler(p).is_err());
            assert!(consultas.apagar(p).is_err());
            assert!(consultas.criar_pasta(p).is_err());
        }
        consultas.criar(Path::new("a.sql"), "", None, None).unwrap();
        assert!(matches!(consultas.mover(Path::new("a.sql"), Path::new("../fora.sql")), Err(Erro::CaminhoInvalido)));
        let (_outro_dir, outra) = ambiente();
        let doc = consultas.ler(Path::new("a.sql")).unwrap();
        assert!(matches!(outra.salvar(&doc), Err(Erro::CaminhoInvalido)));
    }

    #[test]
    fn preserva_bom_e_finais_de_linha() {
        let (dir, consultas) = ambiente();
        for (i, original) in
            ["select 1;\n", "\u{feff}select 1;\r\n", "-- my-gui:  banco=vendas\r\nselect 1;\nselect 2;\r\n"]
                .iter()
                .enumerate()
        {
            let p = PathBuf::from(format!("{i}.sql"));
            fs::write(dir.path().join(&p), original).unwrap();
            let mut doc = consultas.ler(&p).unwrap();
            consultas.salvar(&doc).unwrap();
            assert_eq!(fs::read_to_string(dir.path().join(&p)).unwrap(), *original);
            doc.sql = "select 9;\nselect 10;\n".into();
            let doc = consultas.salvar(&doc).unwrap();
            assert_eq!(doc.original.starts_with('\u{feff}'), original.starts_with('\u{feff}'));
            if original.contains("\r\n") {
                assert!(!doc.original.replace("\r\n", "").contains('\n'));
            }
        }
    }

    #[test]
    fn utf8_invalido_nunca_regravado() {
        let (dir, consultas) = ambiente();
        let p = Path::new("a.sql");
        let doc = consultas.criar(p, "select 1", None, None).unwrap();
        fs::write(dir.path().join(p), [0xff, 0xfe]).unwrap();
        assert!(matches!(consultas.ler(p), Err(Erro::Codificacao)));
        assert!(matches!(consultas.salvar(&doc), Err(Erro::Conflito)));
        assert_eq!(fs::read(dir.path().join(p)).unwrap(), [0xff, 0xfe]);
        assert!(consultas.listar().unwrap().avisos[0].mensagem.contains("UTF-8"));
    }

    #[test]
    fn metadados_validados_sem_credenciais_ou_injecao() {
        let (dir, consultas) = ambiente();
        for v in ["loja banco=outro", "host=exemplo", "usuario@host", "senha\nselect 2", ""] {
            assert!(matches!(consultas.criar(Path::new("a.sql"), "select 1", Some(v), None), Err(Erro::Metadados)));
        }
        assert!(!dir.path().join("a.sql").exists());
        assert!(matches!(
            consultas.criar(Path::new("a.sql"), "-- my-gui: host=exemplo\nselect 1", None, None),
            Err(Erro::Metadados)
        ));
        assert!(!dir.path().join("a.sql").exists());
        fs::write(dir.path().join("a.sql"), "-- my-gui: host=exemplo\nselect 1").unwrap();
        assert!(matches!(consultas.ler(Path::new("a.sql")), Err(Erro::Metadados)));
        let doc = consultas.criar(Path::new("b.sql"), "-- comentario\nselect 1", None, Some("vendas_á$")).unwrap();
        assert_eq!(doc.banco.as_deref(), Some("vendas_á$"));
        assert!(separar("select 1;\n-- my-gui: conexao=loja").unwrap().0.is_none());
        assert!(separar("-- my-gui: conexao=a conexao=b").is_err());
    }

    #[test]
    fn limites_de_tamanho_e_profundidade_com_avisos() {
        let (dir, consultas) = ambiente();
        let grande = dir.path().join("grande.sql");
        File::create(&grande).unwrap().set_len(BYTES_MAXIMOS + 1).unwrap();
        assert!(matches!(consultas.ler(Path::new("grande.sql")), Err(Erro::Tamanho)));
        File::create(dir.path().join("limite.sql")).unwrap().set_len(BYTES_MAXIMOS).unwrap();
        assert_eq!(consultas.ler(Path::new("limite.sql")).unwrap().sql.len() as u64, BYTES_MAXIMOS);
        fs::remove_file(dir.path().join("limite.sql")).unwrap();
        let sql_grande = "x".repeat(BYTES_MAXIMOS as usize + 1);
        assert!(matches!(consultas.criar(Path::new("novo.sql"), &sql_grande, None, None), Err(Erro::Tamanho)));
        let mut pasta = PathBuf::new();
        for _ in 0..PROFUNDIDADE_MAXIMA {
            pasta.push("pasta");
        }
        fs::create_dir_all(dir.path().join(&pasta)).unwrap();
        fs::write(dir.path().join(pasta.join("aceita.sql")), "select 1").unwrap();
        pasta.push("excesso");
        fs::create_dir(dir.path().join(&pasta)).unwrap();
        fs::write(dir.path().join(pasta.join("ignorada.sql")), "select 1").unwrap();
        let lista = consultas.listar().unwrap();
        assert_eq!(lista.consultas.len(), 1);
        assert_eq!(lista.avisos.len(), 2);
        assert!(lista.avisos.iter().any(|a| a.mensagem.contains("8 MB")));
        assert!(lista.avisos.iter().any(|a| a.mensagem.contains("profundidade")));
    }

    #[test]
    fn limite_de_arquivos_inclusive_em_subpastas() {
        let (dir, consultas) = ambiente();
        fs::create_dir(dir.path().join("a")).unwrap();
        for i in 0..=ARQUIVOS_MAXIMOS {
            fs::write(dir.path().join(format!("a/{i:05}.sql")), "select 1").unwrap();
        }
        fs::write(dir.path().join("z.sql"), "select 2").unwrap();
        let lista = consultas.listar().unwrap();
        assert_eq!(lista.consultas.len(), ARQUIVOS_MAXIMOS);
        assert_eq!(lista.consultas.last().unwrap().nome, "04999.sql");
        assert_eq!(lista.avisos.len(), 1);
        assert!(lista.avisos[0].mensagem.contains("5000"));
    }

    #[cfg(unix)]
    #[test]
    fn links_internos_externos_e_ciclos_recusados() {
        use std::os::unix::fs::symlink;
        let (dir, consultas) = ambiente();
        let fora = tempfile::tempdir().unwrap();
        fs::write(fora.path().join("a.sql"), "select 1").unwrap();
        symlink(fora.path(), dir.path().join("fora")).unwrap();
        symlink(fora.path().join("a.sql"), dir.path().join("link.sql")).unwrap();
        symlink(dir.path(), dir.path().join("ciclo")).unwrap();
        for p in ["fora/a.sql", "link.sql", "ciclo/a.sql"] {
            assert!(matches!(consultas.ler(Path::new(p)), Err(Erro::LinkSimbolico)));
            assert!(matches!(consultas.criar(Path::new(p), "", None, None), Err(Erro::LinkSimbolico)));
            assert!(matches!(consultas.apagar(Path::new(p)), Err(Erro::LinkSimbolico)));
        }
        let lista = consultas.listar().unwrap();
        assert_eq!(lista.avisos.len(), 3);
        assert!(lista.consultas.is_empty());
        assert_eq!(fs::read_to_string(fora.path().join("a.sql")).unwrap(), "select 1");
    }

    #[cfg(unix)]
    #[test]
    fn escrita_atomica_privada_e_sem_temporario_residual() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, consultas) = ambiente();
        let p = Path::new("a.sql");
        let doc = consultas.criar(p, "select 1", None, None).unwrap();
        let anterior = File::open(dir.path().join(p)).unwrap();
        let mut doc = doc;
        doc.sql = "select 2".into();
        consultas.salvar(&doc).unwrap();
        let mut antes = String::new();
        (&anterior).read_to_string(&mut antes).unwrap();
        assert_eq!(antes, "select 1");
        assert_eq!(consultas.ler(p).unwrap().sql, "select 2");
        assert_eq!(fs::metadata(dir.path().join(p)).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn salvar_preserva_a_permissao_do_arquivo() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, consultas) = ambiente();
        let p = Path::new("a.sql");
        let mut doc = consultas.criar(p, "select 1", None, None).unwrap();
        fs::set_permissions(dir.path().join(p), fs::Permissions::from_mode(0o644)).unwrap();
        doc.sql = "select 2".into();
        consultas.salvar(&doc).unwrap();
        assert_eq!(fs::metadata(dir.path().join(p)).unwrap().permissions().mode() & 0o777, 0o644);
        assert_eq!(consultas.ler(p).unwrap().sql, "select 2");
    }

    #[test]
    fn listar_le_so_o_cabecalho_e_nao_valida_o_resto() {
        let (dir, consultas) = ambiente();
        // o conteúdo depois do limite de leitura é inválido em UTF-8: a lista ignora, abrir recusa
        let mut bytes = b"-- my-gui: conexao=loja banco=vendas\n".to_vec();
        bytes.resize(20_000, b'a');
        bytes.extend_from_slice(&[0xff, 0xfe]);
        fs::write(dir.path().join("grande.sql"), bytes).unwrap();
        let lista = consultas.listar().unwrap();
        assert!(lista.avisos.is_empty());
        assert_eq!(lista.consultas.len(), 1);
        assert_eq!(lista.consultas[0].conexao.as_deref(), Some("loja"));
        assert_eq!(lista.consultas[0].banco.as_deref(), Some("vendas"));
        assert!(matches!(consultas.ler(Path::new("grande.sql")), Err(Erro::Codificacao)));
    }

    #[test]
    fn listar_aceita_caractere_cortado_pelo_limite_e_recusa_metadados_cortados() {
        let (dir, consultas) = ambiente();
        // o "é" (dois bytes) fica partido no byte 4096: não é erro, porque a linha continua
        let mut bytes = vec![b'a'; 4095];
        bytes.extend_from_slice("é".as_bytes());
        bytes.resize(6000, b'b');
        fs::write(dir.path().join("cortado.sql"), bytes).unwrap();
        let lista = consultas.listar().unwrap();
        assert!(lista.avisos.is_empty());
        assert_eq!(lista.consultas.len(), 1);
        // metadados maiores que o limite de leitura não podem ser interpretados pela metade
        let mut longa = b"-- my-gui: conexao=".to_vec();
        longa.resize(6000, b'a');
        fs::write(dir.path().join("longa.sql"), longa).unwrap();
        let lista = consultas.listar().unwrap();
        assert_eq!(lista.consultas.len(), 1);
        assert_eq!(lista.avisos.len(), 1);
        assert!(lista.avisos[0].mensagem.contains("Metadados"));
    }

    #[test]
    fn pastas_vazias_aparecem_na_lista() {
        let (_dir, consultas) = ambiente();
        consultas.criar_pasta(Path::new("b")).unwrap();
        consultas.criar_pasta(Path::new("a")).unwrap();
        consultas.criar_pasta(Path::new("a/interna")).unwrap();
        let lista = consultas.listar().unwrap();
        assert!(lista.consultas.is_empty());
        assert_eq!(lista.pastas, [PathBuf::from("a"), PathBuf::from("a/interna"), PathBuf::from("b")]);
    }

    #[test]
    fn publicar_sem_hard_link_nunca_sobrescreve_e_remove_so_o_proprio_destino() {
        let (dir, consultas) = ambiente();
        consultas.criar(Path::new("origem.sql"), "select 1", None, None).unwrap();
        consultas.criar(Path::new("ocupado.sql"), "select 2", None, None).unwrap();
        let origem = dir.path().join("origem.sql");
        // o caminho de cópia, usado quando não há hard link, recusa destino existente
        assert!(matches!(copiar_novo(&origem, &dir.path().join("ocupado.sql")), Err(Erro::JaExiste)));
        assert_eq!(fs::read_to_string(dir.path().join("ocupado.sql")).unwrap(), "select 2");
        // origem ausente: nenhum destino é criado
        assert!(copiar_novo(&dir.path().join("sumiu.sql"), &dir.path().join("novo.sql")).is_err());
        assert!(!dir.path().join("novo.sql").exists());
        copiar_novo(&origem, &dir.path().join("copia.sql")).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("copia.sql")).unwrap(), "select 1");
        assert_eq!(fs::read_to_string(&origem).unwrap(), "select 1");
    }

    #[cfg(unix)]
    #[test]
    fn copia_sem_hard_link_mantem_a_permissao_da_origem() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, consultas) = ambiente();
        consultas.criar(Path::new("origem.sql"), "select 1", None, None).unwrap();
        let origem = dir.path().join("origem.sql");
        fs::set_permissions(&origem, fs::Permissions::from_mode(0o640)).unwrap();
        copiar_novo(&origem, &dir.path().join("copia.sql")).unwrap();
        assert_eq!(fs::metadata(dir.path().join("copia.sql")).unwrap().permissions().mode() & 0o777, 0o640);
    }

    #[test]
    fn mover_depois_de_apontar_continua_salvando_no_arquivo_novo() {
        let (dir, consultas) = ambiente();
        consultas.criar_pasta(Path::new("pasta")).unwrap();
        let mut doc = consultas.criar(Path::new("a.sql"), "select 1", None, None).unwrap();
        consultas.mover(Path::new("a.sql"), Path::new("pasta/b.sql")).unwrap();
        // a raiz guardada é a canônica: o caminho novo sai dela, não do tempdir original
        doc.apontar(consultas.raiz.join("pasta/b.sql"));
        assert_eq!(doc.caminho(), consultas.raiz.join("pasta/b.sql"));
        doc.sql = "select 2".into();
        consultas.salvar(&doc).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("pasta/b.sql")).unwrap(), "select 2");
        assert!(!dir.path().join("a.sql").exists());
    }

    #[test]
    fn valor_valido_segue_o_formato_dos_metadados() {
        assert!(valor_valido("loja_1.v-2$"));
        assert!(!valor_valido("loja banco=outro"));
        assert!(!valor_valido("usuario@host"));
        assert!(!valor_valido(""));
    }

    #[test]
    fn corpo_tira_so_a_linha_de_escopo_e_mantem_o_cabecalho_do_grafico() {
        let grafico = "-- my-gui-chart-v1 {\"result\":0}\nselect 1";
        let com_escopo = format!("-- my-gui: conexao=loja banco=vendas\n{grafico}");
        assert_eq!(corpo_do_arquivo(&com_escopo), grafico);
        assert_eq!(corpo_do_arquivo(&format!("\u{feff}{com_escopo}")), grafico);
        assert_eq!(corpo_do_arquivo(grafico), grafico);
        // o arquivo salvo com escopo, lido pela aba, devolve o mesmo corpo
        let (dir, consultas) = ambiente();
        fs::write(dir.path().join("g.sql"), &com_escopo).unwrap();
        assert_eq!(consultas.ler(Path::new("g.sql")).unwrap().sql, grafico);
    }
}
