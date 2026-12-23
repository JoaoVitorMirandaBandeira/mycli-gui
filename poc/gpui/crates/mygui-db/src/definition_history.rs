//! Última definição vista de cada objeto (`SHOW CREATE`), guardada entre sessões para o diff da
//! próxima abertura (#35). Fica num arquivo próprio na mesma pasta do `state.json`, gravado de
//! forma atômica com permissão 0600; a chave não leva senha nem DSN.
//!
//! Limites: os 500 objetos vistos há mais tempo saem, definições acima de 256 KB não são
//! guardadas (e removem a anterior do mesmo objeto) e a soma fica em 8 MB, saindo as vistas há
//! mais tempo. Tabela de motor FEDERATED, CONNECT ou SPIDER, ou com opção `CONNECTION=`, não é
//! guardada. Arquivo ausente, ilegível, corrompido ou acima de 32 MB é tratado como vazio.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use mygui_core::sql::{TokenKind, lex};
use serde_json::{Value, json};

use crate::{ConnInfo, objects::ObjectKind};

/// Objetos mantidos no arquivo; ao passar disso, sai o visto há mais tempo.
pub const MAX_OBJETOS: usize = 500;

/// Tamanho máximo de uma definição guardada, em bytes.
pub const MAX_BYTES_DEFINICAO: usize = 256 * 1024;

/// Tamanho máximo da soma das definições guardadas, em bytes.
pub const MAX_BYTES_TOTAL: usize = 8 * 1024 * 1024;

/// Arquivo maior que isso é tratado como corrompido, sem ser lido.
pub const MAX_BYTES_ARQUIVO: u64 = 32 * 1024 * 1024;

/// Serializa as gravações no mesmo arquivo: a atualização lê, troca a entrada e grava de forma atômica.
static GRAVACAO: Mutex<()> = Mutex::new(());

/// `ddl_seen.json` na mesma pasta do `state.json` (`~/.config/my-gui`).
pub fn path() -> Option<PathBuf> {
    crate::state_file::path().map(|p| p.with_file_name("ddl_seen.json"))
}

/// A definição guardada e quando ela foi vista pela última vez (ms desde 1970).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinicaoSalva {
    pub definicao: String,
    pub visto_em: u64,
}

/// Identidade do objeto para o histórico: `usuário@host:porta`, túnel SSH se houver, banco, tipo
/// e nome. Nunca inclui senha, DSN nem outros dados de conexão.
pub fn chave(info: &ConnInfo, db: &str, kind: ObjectKind, name: &str) -> String {
    json!([info.user, info.host, info.port, info.ssh_host, db, kind.tag(), name,]).to_string()
}

fn entradas(doc: &Value) -> Vec<Value> {
    let Some(lista) = doc.get("objetos").and_then(Value::as_array) else { return Vec::new() };
    lista
        .iter()
        .filter(|v| {
            v.get("chave").and_then(Value::as_str).is_some()
                && v.get("definicao").and_then(Value::as_str).is_some()
                && v.get("visto_em").and_then(Value::as_u64).is_some()
        })
        .cloned()
        .collect()
}

#[derive(Default)]
struct Arquivo {
    lista: Vec<Value>,
    /// O arquivo em disco tinha alguma definição proibida (senha em potencial).
    sensivel: bool,
    /// O arquivo em disco passava de [`MAX_BYTES_ARQUIVO`] e não foi lido.
    grande: bool,
}

/// Tabela cujo DDL pode trazer credencial: motor FEDERATED, CONNECT ou SPIDER, ou opção de
/// tabela `CONNECTION=`. Analisa os tokens (não texto solto), então `CONNECTION=` dentro do
/// COMMENT de uma coluna ou opção não conta. Só olha opções no nível de cima, depois do corpo.
fn definicao_proibida(ddl: &str) -> bool {
    let tokens: Vec<_> = lex(ddl).into_iter().filter(|t| t.kind != TokenKind::Comment).collect();
    let Some(abre) = tokens.iter().position(|t| t.text == "(") else { return false };
    let eh_tabela = tokens[..abre].iter().any(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case("table"));
    if !eh_tabela {
        return false;
    }
    let mut profundidade = 0usize;
    let mut fecha = None;
    for (i, t) in tokens.iter().enumerate().skip(abre) {
        if t.text == "(" {
            profundidade += 1;
        } else if t.text == ")" {
            profundidade = profundidade.saturating_sub(1);
            if profundidade == 0 {
                fecha = Some(i);
                break;
            }
        }
    }
    let Some(fecha) = fecha else { return false };
    let mut profundidade = 0usize;
    let mut i = fecha + 1;
    while i < tokens.len() {
        let t = &tokens[i];
        if t.text == "(" {
            profundidade += 1;
            i += 1;
            continue;
        }
        if t.text == ")" {
            profundidade = profundidade.saturating_sub(1);
            i += 1;
            continue;
        }
        if profundidade == 0 && t.kind == TokenKind::Word {
            if t.text.eq_ignore_ascii_case("connection") {
                return true;
            }
            if t.text.eq_ignore_ascii_case("engine") {
                let mut j = i + 1;
                if tokens.get(j).is_some_and(|n| n.text == "=") {
                    j += 1;
                }
                if let Some(v) = tokens.get(j) {
                    let motor = v.text.trim_matches(|c| matches!(c, '`' | '\'' | '"'));
                    if ["federated", "connect", "spider"].iter().any(|p| motor.eq_ignore_ascii_case(p)) {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn ler_arquivo(path: &Path) -> Arquivo {
    let Ok(meta) = fs::metadata(path) else { return Arquivo::default() };
    if meta.len() > MAX_BYTES_ARQUIVO {
        return Arquivo { grande: true, ..Arquivo::default() };
    }
    let Ok(texto) = fs::read_to_string(path) else { return Arquivo::default() };
    let Ok(doc) = serde_json::from_str::<Value>(&texto) else { return Arquivo::default() };
    let mut sensivel = false;
    let lista = entradas(&doc)
        .into_iter()
        .filter(|v| {
            let proibida = v.get("definicao").and_then(Value::as_str).is_some_and(definicao_proibida);
            sensivel |= proibida;
            !proibida
        })
        .collect();
    Arquivo { lista, sensivel, grande: false }
}

/// Grava a lista. Se o arquivo antigo era grande (não pode ser lido pelo backup) ou tinha
/// definição sensível, ele e o `.bak` saem antes, para a senha não ficar guardada no `.bak`.
fn salvar(path: &Path, arquivo: &Arquivo) -> io::Result<()> {
    if arquivo.sensivel || arquivo.grande {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(path.with_extension("json.bak"));
    }
    let doc = json!({ "objetos": arquivo.lista });
    crate::state_file::save(path, &doc)
}

fn total_bytes(lista: &[Value]) -> usize {
    lista.iter().map(|v| v.get("definicao").and_then(Value::as_str).map_or(0, str::len)).sum()
}

fn buscar(lista: &[Value], chave: &str) -> Option<DefinicaoSalva> {
    lista.iter().rev().find_map(|v| {
        if v.get("chave")?.as_str()? != chave {
            return None;
        }
        Some(DefinicaoSalva {
            definicao: v.get("definicao")?.as_str()?.to_string(),
            visto_em: v.get("visto_em")?.as_u64()?,
        })
    })
}

/// A última definição guardada de `chave`, se o arquivo existir, for legível e tiver a entrada.
/// Se o arquivo tiver definição proibida (credencial), ela sai também do disco ao ser lida.
pub fn obter(path: &Path, chave: &str) -> Option<DefinicaoSalva> {
    let _guarda = GRAVACAO.lock().unwrap_or_else(|e| e.into_inner());
    let arquivo = ler_arquivo(path);
    if arquivo.sensivel {
        let _ = salvar(path, &arquivo);
    }
    buscar(&arquivo.lista, chave)
}

/// Guarda a definição de `chave` como a última vista em `visto_em`. Definição maior que
/// [`MAX_BYTES_DEFINICAO`] ou tabela com credencial não é guardada, e a entrada anterior do mesmo
/// objeto é removida. A soma das definições fica em [`MAX_BYTES_TOTAL`], saindo as vistas há mais
/// tempo (nunca a acabou de ser vista).
pub fn registrar(path: &Path, chave: &str, definicao: &str, visto_em: u64) -> io::Result<()> {
    let proibida = definicao_proibida(definicao);
    let grande = definicao.len() > MAX_BYTES_DEFINICAO;
    let _guarda = GRAVACAO.lock().unwrap_or_else(|e| e.into_inner());
    let mut arquivo = ler_arquivo(path);
    let antes = arquivo.lista.len();
    arquivo.lista.retain(|v| v.get("chave").and_then(Value::as_str) != Some(chave));
    let removeu = arquivo.lista.len() != antes;
    if proibida || grande {
        if removeu || arquivo.sensivel || arquivo.grande {
            salvar(path, &arquivo)?;
        }
        return Ok(());
    }
    arquivo.lista.push(json!({
        "chave": chave,
        "definicao": definicao,
        "visto_em": visto_em,
    }));
    while arquivo.lista.len() > MAX_OBJETOS {
        let mais_antigo = arquivo
            .lista
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| v.get("visto_em").and_then(Value::as_u64).unwrap_or(0))
            .map(|(i, _)| i);
        let Some(indice) = mais_antigo else { break };
        arquivo.lista.remove(indice);
    }
    while total_bytes(&arquivo.lista) > MAX_BYTES_TOTAL {
        let mais_antigo = arquivo
            .lista
            .iter()
            .enumerate()
            .filter(|(_, v)| v.get("chave").and_then(Value::as_str) != Some(chave))
            .min_by_key(|(_, v)| v.get("visto_em").and_then(Value::as_u64).unwrap_or(0))
            .map(|(i, _)| i);
        let Some(indice) = mais_antigo else { break };
        arquivo.lista.remove(indice);
    }
    salvar(path, &arquivo)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(nome: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mygui-ddl-{}-{nome}", std::process::id()));
        _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn info(url: &str) -> ConnInfo {
        ConnInfo::from_url(url).unwrap()
    }

    #[test]
    fn ida_e_volta_e_ausente_ou_corrompido_vira_none() {
        let p = dir("ida").join("ddl_seen.json");
        assert_eq!(obter(&p, "k"), None, "arquivo ausente");
        registrar(&p, "k", "CREATE TABLE `t` (`id` int)", 100).unwrap();
        assert_eq!(
            obter(&p, "k"),
            Some(DefinicaoSalva { definicao: "CREATE TABLE `t` (`id` int)".into(), visto_em: 100 })
        );
        assert_eq!(obter(&p, "outro"), None);

        fs::write(&p, "{ truncado").unwrap();
        assert_eq!(obter(&p, "k"), None, "arquivo corrompido não quebra");
        registrar(&p, "k2", "CREATE TABLE `u` (`id` int)", 200).unwrap();
        assert_eq!(obter(&p, "k2").unwrap().visto_em, 200);
    }

    #[test]
    fn chave_nao_mistura_conexoes_e_nunca_grava_senha() {
        let a = info("mysql://ana:senha-secreta@db.exemplo:3306/app");
        let b = info("mysql://bia:senha-secreta@db.exemplo:3306/app");
        let porta = info("mysql://ana:senha-secreta@db.exemplo:3307/app");
        let host = info("mysql://ana:senha-secreta@outro.exemplo:3306/app");
        let outro_banco = info("mysql://ana:senha-secreta@db.exemplo:3306/outro");
        let direto = info("mysql://ana:senha-secreta@db.exemplo:3306/app");
        let tunel = info("mysql://ana:senha-secreta@db.exemplo:3306/app?ssh_host=bastion");
        let outra_senha = info("mysql://ana:outra-senha@db.exemplo:3306/app");
        let chave_a = chave(&a, "app", ObjectKind::Table, "pedidos");
        for variacao in [
            chave(&b, "app", ObjectKind::Table, "pedidos"),
            chave(&porta, "app", ObjectKind::Table, "pedidos"),
            chave(&host, "app", ObjectKind::Table, "pedidos"),
            chave(&outro_banco, "outro", ObjectKind::Table, "pedidos"),
            chave(&a, "app", ObjectKind::View, "pedidos"),
            chave(&a, "app", ObjectKind::Table, "clientes"),
            chave(&tunel, "app", ObjectKind::Table, "pedidos"),
        ] {
            assert_ne!(chave_a, variacao);
        }
        assert_ne!(
            chave(&direto, "app", ObjectKind::Table, "pedidos"),
            chave(&tunel, "app", ObjectKind::Table, "pedidos")
        );
        assert_eq!(chave_a, chave(&outra_senha, "app", ObjectKind::Table, "pedidos"), "senha não entra na chave");
        assert!(!chave_a.contains("senha"), "chave não pode conter senha: {chave_a}");
        assert!(!chave_a.contains("mysql://"), "chave não leva DSN: {chave_a}");

        let p = dir("conexoes").join("ddl_seen.json");
        registrar(&p, &chave_a, "CREATE TABLE `pedidos` (`id` int)", 10).unwrap();
        assert!(obter(&p, &chave_a).is_some());
        let outro = info("mysql://ana:senha-secreta@db.exemplo:3306/app?ssh_host=bastion");
        assert_eq!(obter(&p, &chave(&outro, "app", ObjectKind::Table, "pedidos")), None);
    }

    #[test]
    fn limite_de_500_objetos_remove_o_visto_ha_mais_tempo() {
        let p = dir("500").join("ddl_seen.json");
        for i in 0..MAX_OBJETOS {
            registrar(&p, &format!("k{i}"), &format!("def {i}"), i as u64).unwrap();
        }
        // Atualizar um existente não pode envelhecê-lo: k0 continua sendo o mais antigo.
        registrar(&p, "k1", "def 1 nova", 10_000).unwrap();
        registrar(&p, "k501", "def 501", 10_001).unwrap();
        assert_eq!(obter(&p, "k0"), None, "o mais antigo saiu");
        // Fora de ordem, sai pelo `visto_em` menor, não pela ordem do arquivo.
        registrar(&p, "k502", "def 502", 1).unwrap();
        assert_eq!(obter(&p, "k502"), None, "o visto há mais tempo saiu");
        assert_eq!(obter(&p, "k1").unwrap().definicao, "def 1 nova");
        assert_eq!(obter(&p, "k501").unwrap().definicao, "def 501");
        let doc: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(doc["objetos"].as_array().unwrap().len(), MAX_OBJETOS);
    }

    #[test]
    fn definicao_maior_que_256_kb_nao_e_guardada() {
        let p = dir("grande").join("ddl_seen.json");
        let limite = "x".repeat(MAX_BYTES_DEFINICAO);
        registrar(&p, "limite", &limite, 1).unwrap();
        assert_eq!(obter(&p, "limite").unwrap().definicao.len(), MAX_BYTES_DEFINICAO);
        let grande = "x".repeat(MAX_BYTES_DEFINICAO + 1);
        registrar(&p, "grande", &grande, 2).unwrap();
        assert_eq!(obter(&p, "grande"), None);
        assert!(obter(&p, "limite").is_some());
        assert!(!fs::read_to_string(&p).unwrap().contains(&grande));
    }

    #[cfg(unix)]
    #[test]
    fn arquivo_fica_so_para_o_dono() {
        use std::os::unix::fs::PermissionsExt as _;
        let p = dir("perm").join("ddl_seen.json");
        registrar(&p, "k", "def", 1).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!p.with_extension("json.tmp").exists(), "temporário não pode ficar para trás");
    }

    fn assert_senha_ausente(pasta: &Path, senha: &str) {
        for entrada in fs::read_dir(pasta).unwrap() {
            let caminho = entrada.unwrap().path();
            if caminho.is_file() {
                let bytes = fs::read(&caminho).unwrap();
                let texto = String::from_utf8_lossy(&bytes);
                assert!(!texto.contains(senha), "senha vazou em {}", caminho.display());
            }
        }
    }

    #[test]
    fn innodb_com_connection_em_comentario_e_guardada() {
        let p = dir("comentario").join("ddl_seen.json");
        let ddl = "CREATE TABLE `t` (\n  `id` int NOT NULL,\n  `obs` varchar(64) DEFAULT NULL COMMENT 'CONNECTION=mysql://u:sintetico@h/db',\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4";
        registrar(&p, "t", ddl, 1).unwrap();
        assert_eq!(obter(&p, "t").unwrap().definicao, ddl);
        let ddl2 = "CREATE TABLE `u` (`id` int) ENGINE=InnoDB COMMENT='ENGINE=FEDERATED CONNECTION=mysql://u:s@h/d'";
        registrar(&p, "u", ddl2, 2).unwrap();
        assert_eq!(obter(&p, "u").unwrap().definicao, ddl2);
    }

    #[test]
    fn tabela_com_credencial_nao_e_guardada_e_entrada_antiga_sai() {
        let pasta = dir("credencial");
        let p = pasta.join("ddl_seen.json");
        let senha = "SENHA-SINTETICA-35";
        let casos = [
            format!("CREATE TABLE `fed` (`id` int) ENGINE=FEDERATED CONNECTION='mysql://u:{senha}@h/db'"),
            format!("CREATE TABLE `con` (`id` int) ENGINE=CONNECT CONNECTION='mysql://u:{senha}@h/db'"),
            format!("CREATE TABLE `spi` (`id` int) ENGINE=SPIDER COMMENT='mysql://u:{senha}@h/db'"),
            format!("CREATE TABLE `opc` (`id` int) ENGINE=InnoDB CONNECTION='mysql://u:{senha}@h/db'"),
            format!("create table `min` (`id` int) engine=federated connection='mysql://u:{senha}@h/db'"),
        ];
        for (i, ddl) in casos.iter().enumerate() {
            let chave = format!("obj{i}");
            registrar(&p, &chave, "CREATE TABLE `x` (`id` int) ENGINE=InnoDB", i as u64).unwrap();
            registrar(&p, &chave, ddl, i as u64 + 10).unwrap();
            assert_eq!(obter(&p, &chave), None, "definição proibida não pode ficar: {ddl}");
            assert_senha_ausente(&pasta, senha);
        }
    }

    #[test]
    fn arquivo_com_credencial_antiga_e_limpo_inclusive_o_bak() {
        let pasta = dir("vazado");
        let p = pasta.join("ddl_seen.json");
        let senha = "SENHA-SINTETICA-BAK-35";
        let ddl = format!("CREATE TABLE `fed` (`id` int) ENGINE=FEDERATED CONNECTION='mysql://u:{senha}@h/db'");
        let doc = json!({
            "objetos": [{ "chave": "fed", "definicao": ddl, "visto_em": 1 }]
        });
        let texto = doc.to_string();
        fs::write(&p, &texto).unwrap();
        fs::write(p.with_extension("json.bak"), &texto).unwrap();
        assert_eq!(obter(&p, "fed"), None, "entrada sensível não é devolvida");
        assert_senha_ausente(&pasta, senha);
        registrar(&p, "outro", "CREATE TABLE `o` (`id` int) ENGINE=InnoDB", 2).unwrap();
        assert_eq!(obter(&p, "fed"), None);
        assert!(obter(&p, "outro").is_some());
        assert_senha_ausente(&pasta, senha);
    }

    #[test]
    fn limite_de_8_mb_tira_as_vistas_ha_mais_tempo_e_mantem_a_recem_vista() {
        let p = dir("total").join("ddl_seen.json");
        let mut objetos = Vec::new();
        for i in 0..32u64 {
            let definicao = format!("{}{i:02}", "x".repeat(MAX_BYTES_DEFINICAO - 2));
            objetos.push(json!({
                "chave": format!("k{i}"),
                "definicao": definicao,
                "visto_em": i + 1,
            }));
        }
        fs::write(&p, json!({ "objetos": objetos }).to_string()).unwrap();
        assert_eq!(total_bytes(&ler_arquivo(&p).lista), MAX_BYTES_TOTAL);
        // `visto_em` menor que todos: ainda assim a recém-vista fica.
        registrar(&p, "novo", "CREATE TABLE `n` (`id` int) ENGINE=InnoDB", 0).unwrap();
        assert!(obter(&p, "novo").is_some(), "a recém-vista não pode sair");
        assert_eq!(obter(&p, "k0"), None, "a vista há mais tempo saiu");
        assert!(obter(&p, "k1").is_some());
        assert!(total_bytes(&ler_arquivo(&p).lista) <= MAX_BYTES_TOTAL);
    }

    #[test]
    fn definicao_grande_remove_entrada_anterior_do_mesmo_objeto() {
        let p = dir("grande-antiga").join("ddl_seen.json");
        registrar(&p, "t", "CREATE TABLE `t` (`id` int) ENGINE=InnoDB", 1).unwrap();
        registrar(&p, "outro", "CREATE TABLE `o` (`id` int) ENGINE=InnoDB", 2).unwrap();
        let grande = "x".repeat(MAX_BYTES_DEFINICAO + 1);
        registrar(&p, "t", &grande, 3).unwrap();
        assert_eq!(obter(&p, "t"), None);
        assert!(obter(&p, "outro").is_some());
        assert!(!fs::read_to_string(&p).unwrap().contains(&grande));
    }

    #[test]
    fn arquivo_acima_de_32_mb_e_tratado_como_corrompido_sem_ler() {
        use std::io::Write as _;
        let p = dir("enorme").join("ddl_seen.json");
        let doc = json!({
            "objetos": [{
                "chave": "antigo",
                "definicao": "CREATE TABLE `t` (`id` int) ENGINE=InnoDB",
                "visto_em": 1,
            }]
        })
        .to_string();
        let mut f = fs::File::create(&p).unwrap();
        f.write_all(doc.as_bytes()).unwrap();
        let bloco = vec![b' '; 1024 * 1024];
        let mut faltam = MAX_BYTES_ARQUIVO as usize + 1 - doc.len();
        while faltam > 0 {
            let n = faltam.min(bloco.len());
            f.write_all(&bloco[..n]).unwrap();
            faltam -= n;
        }
        drop(f);
        assert!(fs::metadata(&p).unwrap().len() > MAX_BYTES_ARQUIVO);
        assert_eq!(obter(&p, "antigo"), None, "arquivo grande é ignorado sem ler");
        registrar(&p, "novo", "CREATE TABLE `n` (`id` int) ENGINE=InnoDB", 2).unwrap();
        assert!(obter(&p, "novo").is_some());
        assert!(fs::metadata(&p).unwrap().len() <= MAX_BYTES_ARQUIVO);
        assert!(!p.with_extension("json.bak").exists(), "arquivo grande não vira .bak");
    }
}
