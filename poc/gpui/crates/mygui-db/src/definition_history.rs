//! Última definição vista de cada objeto (`SHOW CREATE`), guardada entre sessões para o diff da
//! próxima abertura (#35). Fica num arquivo próprio na mesma pasta do `state.json`, gravado de
//! forma atômica com permissão 0600; a chave não leva senha nem DSN.
//!
//! Limites: os 500 objetos vistos há mais tempo saem e definições acima de 256 KB não são
//! guardadas. Arquivo ausente, ilegível ou corrompido é tratado como vazio.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::{ConnInfo, objects::ObjectKind};

/// Objetos mantidos no arquivo; ao passar disso, sai o visto há mais tempo.
pub const MAX_OBJETOS: usize = 500;

/// Tamanho máximo de uma definição guardada, em bytes.
pub const MAX_BYTES_DEFINICAO: usize = 256 * 1024;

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

fn ler_arquivo(path: &Path) -> Vec<Value> {
    let Ok(texto) = fs::read_to_string(path) else { return Vec::new() };
    let Ok(doc) = serde_json::from_str::<Value>(&texto) else { return Vec::new() };
    entradas(&doc)
}

fn ler(path: &Path, chave: &str) -> Option<DefinicaoSalva> {
    let arquivo = ler_arquivo(path);
    arquivo.iter().rev().find_map(|v| {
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
pub fn obter(path: &Path, chave: &str) -> Option<DefinicaoSalva> {
    ler(path, chave)
}

/// Guarda a definição de `chave` como a última vista em `visto_em`. Definição maior que
/// [`MAX_BYTES_DEFINICAO`] não é guardada; o arquivo anterior fica como estava.
pub fn registrar(path: &Path, chave: &str, definicao: &str, visto_em: u64) -> io::Result<()> {
    if definicao.len() > MAX_BYTES_DEFINICAO {
        return Ok(());
    }
    let _guarda = GRAVACAO.lock().unwrap_or_else(|e| e.into_inner());
    let mut lista = ler_arquivo(path);
    lista.retain(|v| v.get("chave").and_then(Value::as_str) != Some(chave));
    lista.push(json!({
        "chave": chave,
        "definicao": definicao,
        "visto_em": visto_em,
    }));
    while lista.len() > MAX_OBJETOS {
        let mais_antigo = lista
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| v.get("visto_em").and_then(Value::as_u64).unwrap_or(0))
            .map(|(i, _)| i);
        let Some(indice) = mais_antigo else { break };
        lista.remove(indice);
    }
    let doc = json!({ "objetos": lista });
    crate::state_file::save(path, &doc)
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
}
