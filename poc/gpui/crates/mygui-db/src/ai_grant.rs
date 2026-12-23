//! Permissão para mandar as linhas do resultado à IA ("Perguntar ao resultado", #40). Desligada de
//! fábrica. Conexão salva: a permissão vai para `state.json`, na seção `ai`, em `result_grants`, presa
//! ao alias E ao dono `usuário@host:porta`, com ` via <ssh_host>` quando há túnel SSH (se o alias passar
//! a apontar para outro servidor, usuário ou túnel, não vale mais). Conexão sem alias: vale só nesta
//! sessão (o chamador guarda o `HashSet` de donos).
//!
//! [`decide`] é a trava: lê o `state.json` e o `~/.myclirc` de caminhos recebidos, e recusa quando não
//! consegue ler, e também enquanto o `state.json` tiver a pendência de recuperação sem OK no my-gui (#274).
//! O `state.json` é lido sem cair no `.bak` ([`state_file::load_estrito`]): o `.bak` é o
//! estado anterior, e pode não ter a marca de Produção ou ainda ter uma permissão já retirada. Produção
//! também vale pelo servidor: quem
//! aponta para o mesmo servidor de uma conexão salva marcada como Produção é recusado, qualquer que seja o
//! usuário e mesmo sem alias. Com túnel SSH e host de loopback (`localhost`, `127.x.x.x`, `::1`), o host é
//! visto de dentro do servidor SSH, então só conta o mesmo `ssh_host` (ver [`mesmo_servidor`]).
use std::collections::HashSet;
use std::fs;
use std::io;
use std::net::IpAddr;
use std::path::Path;

use serde_json::{Value, json};

use crate::state_file::{self, Environment, StateError};
use crate::{ConnInfo, saved, vault};

/// A conexão de onde veio o resultado: o alias (`None` se não é salva), o dono (ver [`dono`]) e o
/// servidor (`host`, `porta` e o túnel `ssh_host`), para a trava de Produção pelo servidor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskOrigin {
    pub alias: Option<String>,
    pub owner: String,
    pub host: String,
    pub port: u16,
    pub ssh_host: Option<String>,
}

impl AskOrigin {
    pub fn new(alias: Option<String>, info: &ConnInfo) -> Self {
        Self { alias, owner: dono(info), host: info.host.clone(), port: info.port, ssh_host: info.ssh_host.clone() }
    }
}

/// O dono da permissão: `usuário@host:porta`, e ` via <ssh_host>` quando há túnel SSH. O túnel entra mesmo
/// com host remoto, porque o mesmo `host:porta` por outro túnel pode ser outro servidor. A chave da senha no cofre
/// continua sendo [`vault::account`].
fn dono(info: &ConnInfo) -> String {
    match &info.ssh_host {
        Some(tunel) => format!("{} via {tunel}", vault::account(info)),
        None => vault::account(info),
    }
}

/// Uma permissão salva para um alias e um dono.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub alias: String,
    pub owner: String,
}

/// O que vale agora para mandar as linhas: Produção bloqueia sempre; sem permissão, pede; com ela, segue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acesso {
    Producao,
    Pedir,
    Permitida,
}

/// As permissões de `ai.result_grants`; entrada malformada é ignorada.
pub fn grants(doc: &Value) -> Vec<Grant> {
    doc.get("ai")
        .and_then(|ai| ai.get("result_grants"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|g| {
            Some(Grant { alias: g.get("alias")?.as_str()?.to_string(), owner: g.get("owner")?.as_str()?.to_string() })
        })
        .collect()
}

/// Concede a permissão a `alias` + `owner` (sem repetir) e mantém o resto do documento.
pub fn grant(path: &Path, alias: &str, owner: &str) -> Result<(), StateError> {
    edit(path, |list| {
        list.retain(|g| !(g.alias == alias && g.owner == owner));
        list.push(Grant { alias: alias.into(), owner: owner.into() });
    })
}

/// Retira a permissão de `alias` + `owner`; sem ela, nada muda.
pub fn revoke(path: &Path, alias: &str, owner: &str) -> Result<(), StateError> {
    edit(path, |list| list.retain(|g| !(g.alias == alias && g.owner == owner)))
}

fn edit(path: &Path, change: impl FnOnce(&mut Vec<Grant>)) -> Result<(), StateError> {
    // com a trava do processo e a leitura estrita: um `state.json` ilegível não pode ser regravado sem as
    // outras seções, e o `.bak` (o estado anterior) não pode voltar a valer como se fosse o atual
    state_file::atualiza_estrito(path, |doc| {
        let mut list = grants(doc);
        change(&mut list);
        let entries: Vec<Value> = list.iter().map(|g| json!({ "alias": g.alias, "owner": g.owner })).collect();
        let Some(root) = doc.as_object_mut() else {
            return Err(StateError::Io(io::Error::other("state.json não é um objeto")));
        };
        let ai = root.entry("ai").or_insert_with(|| json!({}));
        if !ai.is_object() {
            *ai = json!({});
        }
        if let Some(ai) = ai.as_object_mut() {
            ai.insert("result_grants".into(), Value::Array(entries));
        }
        Ok(())
    })
}

/// As conexões salvas do `~/.myclirc`, com leitura estrita: sem o arquivo (ou sem HOME) é lista vazia;
/// arquivo que existe e não lê (permissão, não UTF-8, pasta no lugar) recusa.
fn conexoes_salvas(myclirc: Option<&Path>) -> Result<Vec<saved::SavedConnection>, String> {
    let Some(path) = myclirc else { return Ok(Vec::new()) };
    match fs::read_to_string(path) {
        Ok(text) => Ok(saved::parse(&text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("não consegui ler o ~/.myclirc ({e}), então não envio linhas")),
    }
}

/// O host sem colchetes e sem diferenciar maiúsculas. Todo loopback (`localhost`, `127.x.x.x`, `::1`) vira
/// a forma `localhost`, porque é a mesma máquina; o resto fica como está.
fn normaliza_host(host: &str) -> String {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    let loopback = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if loopback { "localhost".into() } else { host }
}

/// A conexão `info` é o mesmo servidor da origem (qualquer usuário): mesma porta e mesmo host. Com host de
/// loopback, o host é a máquina vista de dentro do servidor SSH, então só conta o mesmo `ssh_host` (os dois
/// sem túnel, ou o mesmo destino, sem diferenciar maiúsculas). Host remoto compara só `host:porta`, com ou
/// sem túnel.
fn mesmo_servidor(info: &ConnInfo, origem: &AskOrigin) -> bool {
    let host = normaliza_host(&info.host);
    if info.port != origem.port || host != normaliza_host(&origem.host) {
        return false;
    }
    if host != "localhost" {
        return true;
    }
    match (&info.ssh_host, &origem.ssh_host) {
        (None, None) => true,
        (Some(tunel), Some(outro)) => tunel.eq_ignore_ascii_case(outro),
        _ => false,
    }
}

/// A decisão de acesso com o que está no disco agora. `Err` é recusa: o `state.json` ou o `~/.myclirc`
/// não lê, o `state.json` foi recuperado e o alerta ainda não foi confirmado no my-gui (#274), ou o alias da
/// origem não existe mais no `~/.myclirc` com o mesmo dono (renomeado, apagado ou repontado).
pub fn decide(
    state: &Path,
    myclirc: Option<&Path>,
    origin: &AskOrigin,
    session: &HashSet<String>,
) -> Result<Acesso, String> {
    let doc = state_file::load_estrito(state)
        .map_err(|e| format!("não consegui ler o state.json ({e}), então não envio linhas"))?;
    // as marcas de Produção ainda não foram conferidas no my-gui: nenhuma origem recebe linhas (como no MCP)
    if state_file::recuperacao_pendente(&doc).is_some() {
        return Err(
            "o state.json foi recuperado da cópia anterior e as marcas de Produção ainda não foram conferidas: confirme o alerta do state.json no my-gui (se você o dispensou, ele volta ao fechar a janela, ao salvar uma conexão ou na próxima abertura). “Perguntar ao resultado” volta a atender depois do OK.".into(),
        );
    }
    let salvas = conexoes_salvas(myclirc)?;
    let marcadas = state_file::environments(&doc);
    // Produção pelo servidor: a origem sem alias (ou com outro alias) no mesmo servidor de uma conexão de
    // Produção é recusada, e nada da sessão vence isso
    let producao_no_servidor = salvas
        .iter()
        .any(|s| marcadas.get(&s.alias) == Some(&Environment::Production) && mesmo_servidor(&s.info, origin));
    if producao_no_servidor {
        return Ok(Acesso::Producao);
    }
    let Some(alias) = &origin.alias else {
        return Ok(if session.contains(&origin.owner) { Acesso::Permitida } else { Acesso::Pedir });
    };
    if marcadas.get(alias).copied().unwrap_or_default() == Environment::Production {
        return Ok(Acesso::Producao);
    }
    if !salvas.iter().any(|s| &s.alias == alias && dono(&s.info) == origin.owner) {
        return Err(format!("a conexão “{alias}” mudou ou não está mais no ~/.myclirc: execute a consulta de novo"));
    }
    let permitida = grants(&doc).iter().any(|g| &g.alias == alias && g.owner == origin.owner);
    Ok(if permitida { Acesso::Permitida } else { Acesso::Pedir })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mygui_core::session::Session;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mygui-grant-{}-{name}", std::process::id()));
        _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// `~/.myclirc` com `local` (porta 3398) e `prod` em outro servidor, só com dados sintéticos.
    fn myclirc(dir: &Path, local: &str) -> PathBuf {
        let p = dir.join("myclirc");
        fs::write(&p, format!("[alias_dsn]\nlocal = mysql://{local}\nprod = mysql://app@db.exemplo:3306/vendas\n"))
            .unwrap();
        p
    }

    /// Uma origem a partir de uma URL sintética, com o alias dado (`None`: sem alias).
    fn origem(alias: Option<&str>, url: &str) -> AskOrigin {
        AskOrigin::new(alias.map(String::from), &ConnInfo::from_url(url).unwrap())
    }

    /// `state.json` com a conexão `alias` marcada como Produção (dado sintético).
    fn marca_producao(state: &Path, alias: &str) {
        fs::write(state, format!(r#"{{"connections":{{"{alias}":{{"environment":"production"}}}}}}"#)).unwrap();
    }

    #[test]
    fn sem_permissao_pede_e_com_a_concessao_segue() {
        let d = dir("pede");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        let dono = "root@127.0.0.1:3398";
        let none = HashSet::new();
        let local = origem(Some("local"), "mysql://root@127.0.0.1:3398");
        assert_eq!(decide(&state, Some(&rc), &local, &none), Ok(Acesso::Pedir));
        grant(&state, "local", dono).unwrap();
        assert_eq!(decide(&state, Some(&rc), &local, &none), Ok(Acesso::Permitida));
        // outro dono no mesmo alias: o ~/.myclirc não tem esse dono, então recusa (não pede)
        let outro = origem(Some("local"), "mysql://outro@127.0.0.1:3398");
        assert!(decide(&state, Some(&rc), &outro, &none).is_err());
        revoke(&state, "local", dono).unwrap();
        assert_eq!(decide(&state, Some(&rc), &local, &none), Ok(Acesso::Pedir));
    }

    #[test]
    fn alias_repontado_ou_renomeado_perde_a_permissao() {
        let d = dir("repontado");
        let state = d.join("state.json");
        let dono = "root@127.0.0.1:3398";
        grant(&state, "local", dono).unwrap();
        let local = origem(Some("local"), "mysql://root@127.0.0.1:3398");
        // o alias agora aponta para outro usuário: recusa, e não aproveita a permissão antiga
        let rc = myclirc(&d, "outro:segredo@127.0.0.1:3398/demo");
        assert!(decide(&state, Some(&rc), &local, &HashSet::new()).is_err());
        // alias apagado do ~/.myclirc: recusa
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        let sumiu = origem(Some("sumiu"), "mysql://root@127.0.0.1:3398");
        assert!(decide(&state, Some(&rc), &sumiu, &HashSet::new()).is_err());
        // sem ~/.myclirc (sem HOME): recusa
        assert!(decide(&state, None, &local, &HashSet::new()).is_err());
    }

    #[test]
    fn producao_bloqueia_mesmo_com_permissao() {
        let d = dir("producao");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        let dono = "root@127.0.0.1:3398";
        // a permissão existe e a marca de Produção também: a marca vence
        let doc = json!({
            "connections": { "local": { "environment": "production" } },
            "ai": { "result_grants": [{ "alias": "local", "owner": dono }] }
        });
        state_file::save(&state, &doc).unwrap();
        let local = origem(Some("local"), "mysql://root@127.0.0.1:3398");
        assert_eq!(decide(&state, Some(&rc), &local, &HashSet::new()), Ok(Acesso::Producao));
    }

    #[test]
    fn producao_pelo_servidor_recusa_sem_alias_e_qualquer_usuario() {
        let d = dir("servidor");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        marca_producao(&state, "prod");
        // o servidor de `prod` (db.exemplo:3306), com outro usuário e em maiúsculas: recusa
        let outro_usuario = origem(None, "mysql://ana@DB.Exemplo:3306/outro");
        assert_eq!(decide(&state, Some(&rc), &outro_usuario, &HashSet::new()), Ok(Acesso::Producao));
        // a permissão de sessão para o dono não vence Produção
        let mut sessao = HashSet::new();
        sessao.insert(outro_usuario.owner.clone());
        assert_eq!(decide(&state, Some(&rc), &outro_usuario, &sessao), Ok(Acesso::Producao));
        // sem ~/.myclirc (sem conexões salvas), não há servidor de Produção para comparar: segue
        assert_eq!(decide(&state, None, &outro_usuario, &HashSet::new()), Ok(Acesso::Pedir));
    }

    #[test]
    fn producao_pelo_servidor_compara_localhost_e_a_porta() {
        let d = dir("servidor-porta");
        let state = d.join("state.json");
        // `local` é a conexão de Produção, em localhost:3398
        let rc = d.join("myclirc");
        fs::write(&rc, "[alias_dsn]\nlocal = mysql://root:segredo@localhost:3398/demo\n").unwrap();
        marca_producao(&state, "local");
        // 127.0.0.1 é o mesmo servidor que localhost: recusa
        let ip = origem(None, "mysql://ana@127.0.0.1:3398/x");
        assert_eq!(decide(&state, Some(&rc), &ip, &HashSet::new()), Ok(Acesso::Producao));
        // outra porta no mesmo host é outro servidor: segue (pede a permissão)
        let outra_porta = origem(None, "mysql://ana@127.0.0.1:3399/x");
        assert_eq!(decide(&state, Some(&rc), &outra_porta, &HashSet::new()), Ok(Acesso::Pedir));
    }

    /// `~/.myclirc` com as linhas `conteudo` (além de `prod`, marcada como Produção no `state.json`).
    fn com_prod(d: &Path, conteudo: &str) -> (PathBuf, PathBuf) {
        let rc = d.join("myclirc");
        fs::write(&rc, format!("[alias_dsn]\n{conteudo}")).unwrap();
        let state = d.join("state.json");
        marca_producao(&state, "prod");
        (state, rc)
    }

    #[test]
    fn producao_pelo_tunel_so_bloqueia_o_mesmo_tunel() {
        let d = dir("tunel");
        // `prod` é um banco que o túnel `bastion-prod` vê como 127.0.0.1:3306 (dado sintético)
        let (state, rc) = com_prod(
            &d,
            "local = mysql://root:segredo@127.0.0.1:3306/demo\n\
             prod = mysql://app:segredo@127.0.0.1:3306/vendas?ssh_host=bastion-prod\n",
        );
        let none = HashSet::new();
        // o local sem túnel é outro servidor: não é bloqueado como Produção (pede a permissão)
        let sem_tunel = origem(None, "mysql://ana@127.0.0.1:3306/x");
        assert_eq!(decide(&state, Some(&rc), &sem_tunel, &none), Ok(Acesso::Pedir));
        // o mesmo túnel (com maiúsculas trocadas) é o servidor de Produção
        let mesmo = origem(None, "mysql://ana@127.0.0.1:3306/x?ssh_host=BASTION-prod");
        assert_eq!(decide(&state, Some(&rc), &mesmo, &none), Ok(Acesso::Producao));
        // outro túnel: outro servidor
        let outro = origem(None, "mysql://ana@127.0.0.1:3306/x?ssh_host=outro-bastion");
        assert_eq!(decide(&state, Some(&rc), &outro, &none), Ok(Acesso::Pedir));
        // e a Produção sem túnel não bloqueia a origem que passa pelo túnel
        let d = dir("tunel-direto");
        let (state, rc) = com_prod(
            &d,
            "local = mysql://root:segredo@127.0.0.1:3306/demo\nprod = mysql://app:segredo@127.0.0.1:3306/vendas\n",
        );
        assert_eq!(decide(&state, Some(&rc), &mesmo, &none), Ok(Acesso::Pedir));
    }

    #[test]
    fn producao_em_host_remoto_bloqueia_direto_e_pelo_tunel() {
        let d = dir("remoto");
        // `prod` é um banco remoto (dado sintético), acessado por um túnel
        let (state, rc) = com_prod(&d, "prod = mysql://app:segredo@db.exemplo:3306/vendas?ssh_host=bastion-prod\n");
        for url in [
            "mysql://ana@DB.Exemplo:3306/x",
            "mysql://ana@db.exemplo:3306/x?ssh_host=bastion-prod",
            "mysql://ana@db.exemplo:3306/x?ssh_host=outro-bastion",
        ] {
            assert_eq!(decide(&state, Some(&rc), &origem(None, url), &HashSet::new()), Ok(Acesso::Producao), "{url}");
        }
    }

    #[test]
    fn loopback_e_o_mesmo_servidor_em_localhost_ip_e_ipv6() {
        let d = dir("loopback");
        let (state, rc) = com_prod(&d, "prod = mysql://app:segredo@[::1]:3398/vendas\n");
        for url in [
            "mysql://ana@localhost:3398/x",
            "mysql://ana@127.0.0.1:3398/x",
            "mysql://ana@127.0.0.2:3398/x",
            "mysql://ana@[::1]:3398/x",
        ] {
            assert_eq!(decide(&state, Some(&rc), &origem(None, url), &HashSet::new()), Ok(Acesso::Producao), "{url}");
        }
        // o host guardado entre colchetes (`[::1]`) é o mesmo `::1`
        let mut info = ConnInfo::from_url("mysql://ana@127.0.0.1:3398/x").unwrap();
        info.host = "[::1]".into();
        assert_eq!(decide(&state, Some(&rc), &AskOrigin::new(None, &info), &HashSet::new()), Ok(Acesso::Producao));
        // outra porta é outro servidor; e um nome que só começa com 127.0.0.1 é host remoto
        assert_eq!(
            decide(&state, Some(&rc), &origem(None, "mysql://ana@localhost:3399/x"), &HashSet::new()),
            Ok(Acesso::Pedir)
        );
        assert_eq!(
            decide(&state, Some(&rc), &origem(None, "mysql://ana@127.0.0.1.exemplo:3398/x"), &HashSet::new()),
            Ok(Acesso::Pedir)
        );
    }

    #[test]
    fn alias_irmao_no_servidor_de_producao_recusa() {
        let d = dir("irmao");
        let state = d.join("state.json");
        // `local` não é de Produção, mas está no mesmo host:porta de `prod`, que é
        let rc = d.join("myclirc");
        fs::write(
            &rc,
            "[alias_dsn]\nlocal = mysql://root:segredo@127.0.0.1:3398/demo\nprod = mysql://app@127.0.0.1:3398/vendas\n",
        )
        .unwrap();
        marca_producao(&state, "prod");
        let local = origem(Some("local"), "mysql://root@127.0.0.1:3398");
        grant(&state, "local", "root@127.0.0.1:3398").unwrap();
        assert_eq!(decide(&state, Some(&rc), &local, &HashSet::new()), Ok(Acesso::Producao));
    }

    #[test]
    fn myclirc_ilegivel_recusa_e_ausente_segue() {
        let d = dir("myclirc-ilegivel");
        let state = d.join("state.json");
        let sem_alias = origem(None, "mysql://ana@10.0.0.9:3306");
        // ausente: segue (pede a permissão)
        let ausente = d.join("nao-existe");
        assert_eq!(decide(&state, Some(&ausente), &sem_alias, &HashSet::new()), Ok(Acesso::Pedir));
        // não UTF-8: existe e não lê, então recusa
        let bruto = d.join("bruto");
        fs::write(&bruto, [0xff, 0xfe, b'a']).unwrap();
        assert!(decide(&state, Some(&bruto), &sem_alias, &HashSet::new()).is_err());
        // pasta no lugar do arquivo: também não lê, recusa
        assert!(decide(&state, Some(&d), &sem_alias, &HashSet::new()).is_err());
    }

    #[test]
    fn state_ilegivel_recusa() {
        let d = dir("ilegivel");
        let state = d.join("state.json");
        fs::write(&state, "{ truncado").unwrap();
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        assert!(
            decide(&state, Some(&rc), &origem(Some("local"), "mysql://root@127.0.0.1:3398"), &HashSet::new()).is_err()
        );
    }

    #[test]
    fn conexao_sem_alias_vale_so_na_sessao() {
        let d = dir("sessao");
        let state = d.join("state.json");
        let mut sessao = HashSet::new();
        let sem_alias = origem(None, "mysql://ana@10.0.0.9:3306");
        assert_eq!(decide(&state, None, &sem_alias, &sessao), Ok(Acesso::Pedir));
        sessao.insert("ana@10.0.0.9:3306".into());
        assert_eq!(decide(&state, None, &sem_alias, &sessao), Ok(Acesso::Permitida));
        // nada gravado em disco para conexão sem alias
        assert!(grants(&state_file::load(&state)).is_empty());
    }

    #[test]
    fn gravar_permissao_preserva_a_secao_ai_e_o_resto() {
        let d = dir("preserva");
        let state = d.join("state.json");
        state_file::save(&state, &json!({ "ai": { "provider": "ollama", "model": "m" }, "hist": [1] })).unwrap();
        grant(&state, "local", "root@127.0.0.1:3398").unwrap();
        grant(&state, "local", "root@127.0.0.1:3398").unwrap(); // sem repetir
        let doc = state_file::load(&state);
        assert_eq!(doc["ai"]["provider"], "ollama");
        assert_eq!(doc["hist"], json!([1]));
        assert_eq!(grants(&doc), vec![Grant { alias: "local".into(), owner: "root@127.0.0.1:3398".into() }]);
        // a tela de configurações grava a IA de novo: a permissão fica, a configuração troca
        state_file::set_ai_settings(&state, json!({ "provider": "claude-cli" })).unwrap();
        let doc = state_file::load(&state);
        assert_eq!(doc["ai"]["provider"], "claude-cli");
        assert!(doc["ai"].get("model").is_none(), "chave de configuração antiga sai");
        assert_eq!(grants(&doc).len(), 1);
    }

    #[test]
    fn so_permissao_nao_liga_a_ia() {
        let d = dir("so-permissao");
        let state = d.join("state.json");
        grant(&state, "local", "root@127.0.0.1:3398").unwrap();
        // sem `provider`, a configuração da IA não lê: `AiSettings::from_doc` dá `None` (checado no mygui-ai)
        let doc = state_file::load(&state);
        assert!(doc["ai"].get("provider").is_none());
    }

    #[test]
    fn gravar_em_state_ilegivel_recusa_sem_apagar() {
        let d = dir("ilegivel-grava");
        let state = d.join("state.json");
        fs::write(&state, "{ truncado").unwrap();
        assert!(grant(&state, "local", "root@127.0.0.1:3398").is_err());
        assert_eq!(fs::read_to_string(&state).unwrap(), "{ truncado");
    }

    const DONO: &str = "root@127.0.0.1:3398";

    /// Os bytes do `state.json` e do `.bak` de `d`, para ver que nada foi regravado.
    fn bytes(d: &Path) -> (Option<String>, Option<String>) {
        let ler = |p: PathBuf| fs::read_to_string(p).ok();
        (ler(d.join("state.json")), ler(d.join("state.json.bak")))
    }

    /// Recusa a trava e as duas gravações, e nada muda no disco.
    fn recusa_sem_mexer(d: &Path, state: &Path, rc: &Path) {
        let local = origem(Some("local"), "mysql://root@127.0.0.1:3398");
        let antes = bytes(d);
        assert!(decide(state, Some(rc), &local, &HashSet::new()).is_err(), "a trava recusa");
        assert!(grant(state, "local", DONO).is_err(), "conceder recusa");
        assert!(revoke(state, "local", DONO).is_err(), "retirar recusa");
        assert_eq!(bytes(d), antes, "nada foi regravado");
    }

    #[test]
    fn state_corrompido_nao_libera_pelo_bak_com_permissao() {
        let d = dir("bak-permissao");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        grant(&state, "local", DONO).unwrap();
        // agora o `.bak` tem a permissão e o principal, vazio, vai para o `.bak`
        state_file::save(&state, &json!({})).unwrap();
        fs::write(&state, "{ truncado").unwrap();
        // o `load_checked` daria a permissão do `.bak`: é o que a trava não pode usar
        assert_eq!(grants(&state_file::load_checked(&state).unwrap()).len(), 1);
        recusa_sem_mexer(&d, &state, &rc);
    }

    #[test]
    fn state_corrompido_nao_libera_pelo_bak_com_permissao_retirada() {
        let d = dir("bak-retirada");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        // a permissão foi retirada no principal, mas o `.bak` ainda a tem
        grant(&state, "local", DONO).unwrap();
        revoke(&state, "local", DONO).unwrap();
        fs::write(&state, "{ truncado").unwrap();
        assert_eq!(grants(&state_file::load_checked(&state).unwrap()).len(), 1);
        recusa_sem_mexer(&d, &state, &rc);
        // o `.bak` sem a permissão (ela saiu antes) também recusa: não vira "pede de novo"
        let d = dir("bak-sem-permissao");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        grant(&state, "local", DONO).unwrap();
        revoke(&state, "local", DONO).unwrap();
        state_file::save(&state, &json!({})).unwrap(); // o `.bak` vira o estado sem permissão
        fs::write(&state, "{ truncado").unwrap();
        assert_eq!(grants(&state_file::load_checked(&state).unwrap()).len(), 0);
        recusa_sem_mexer(&d, &state, &rc);
    }

    #[test]
    fn state_corrompido_nao_libera_pelo_bak_sem_producao() {
        let d = dir("bak-producao");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        // o `.bak` é de antes da marca de Produção; o principal, com a marca, fica ilegível
        state_file::save(&state, &json!({ "ai": { "result_grants": [{ "alias": "local", "owner": DONO }] } })).unwrap();
        let com_producao = json!({
            "connections": { "local": { "environment": "production" } },
            "ai": { "result_grants": [{ "alias": "local", "owner": DONO }] }
        });
        state_file::save(&state, &com_producao).unwrap();
        fs::write(&state, "{ truncado").unwrap();
        assert_eq!(grants(&state_file::load_checked(&state).unwrap()).len(), 1);
        recusa_sem_mexer(&d, &state, &rc);
    }

    /// Com a pendência de recuperação no arquivo, a IA recusa (inclusive origem sem alias), e o OK libera de novo. A
    /// marca de Produção que só a memória tinha entra no arquivo com o OK, e então a trava a vê.
    #[test]
    fn pendencia_recusa_ate_o_ok_e_o_ok_grava_a_producao_da_memoria() {
        let d = dir("pendente");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        grant(&state, "local", DONO).unwrap();
        state_file::save(&state, &json!({})).unwrap(); // o `.bak` tem a permissão
        fs::write(&state, "{ truncado").unwrap();
        state_file::recupera(&state).unwrap();
        let local = origem(Some("local"), "mysql://root@127.0.0.1:3398");
        let erro = decide(&state, Some(&rc), &local, &HashSet::new()).unwrap_err();
        assert!(erro.contains("recuperado") && erro.contains("alerta"), "{erro}");
        let sem_alias = origem(None, "mysql://ana@10.0.0.9:3306");
        let sessao = HashSet::from(["ana@10.0.0.9:3306".to_string()]);
        assert!(decide(&state, Some(&rc), &sem_alias, &sessao).is_err());
        // o OK sem marca nova: volta a valer a permissão
        let sem = HashSet::new();
        state_file::confirma_recuperacao(&state, &sem, &sem).unwrap();
        assert_eq!(decide(&state, Some(&rc), &local, &HashSet::new()), Ok(Acesso::Permitida));

        // a Produção que só a memória tinha: o OK a grava, e a trava recusa a origem
        let d = dir("pendente-producao");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        grant(&state, "local", DONO).unwrap();
        state_file::save(&state, &json!({})).unwrap();
        fs::write(&state, "{ truncado").unwrap();
        state_file::recupera(&state).unwrap();
        let memoria = HashSet::from(["local".to_string()]);
        state_file::confirma_recuperacao(&state, &memoria, &sem).unwrap();
        assert_eq!(decide(&state, Some(&rc), &local, &HashSet::new()), Ok(Acesso::Producao));
    }

    #[test]
    fn state_que_nao_e_objeto_recusa_mesmo_com_bak_bom() {
        let d = dir("nao-objeto");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        grant(&state, "local", DONO).unwrap();
        state_file::save(&state, &json!({})).unwrap();
        fs::write(&state, "[1, 2]").unwrap();
        recusa_sem_mexer(&d, &state, &rc);
    }

    #[test]
    fn state_faltando_com_bak_recusa() {
        let d = dir("faltando-bak");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        grant(&state, "local", DONO).unwrap();
        state_file::save(&state, &json!({})).unwrap();
        fs::remove_file(&state).unwrap();
        recusa_sem_mexer(&d, &state, &rc);
        assert!(!state.exists(), "conceder não criou o state.json");
    }

    #[test]
    fn state_e_bak_faltando_pede_permissao() {
        let d = dir("ambos-faltando");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        let local = origem(Some("local"), "mysql://root@127.0.0.1:3398");
        assert_eq!(decide(&state, Some(&rc), &local, &HashSet::new()), Ok(Acesso::Pedir));
        grant(&state, "local", DONO).unwrap();
        assert_eq!(decide(&state, Some(&rc), &local, &HashSet::new()), Ok(Acesso::Permitida));
    }

    #[test]
    fn alias_com_outro_host_ou_porta_perde_a_permissao() {
        let d = dir("host-porta");
        let state = d.join("state.json");
        let antigo = origem(Some("local"), "mysql://root@127.0.0.1:3398");
        grant(&state, "local", &antigo.owner).unwrap();
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3398/demo");
        assert_eq!(decide(&state, Some(&rc), &antigo, &HashSet::new()), Ok(Acesso::Permitida));
        // o alias passa a outro host (mesmo usuário e porta): a origem antiga recusa, a nova pede de novo
        let rc = myclirc(&d, "root:segredo@192.0.2.10:3398/demo");
        assert!(decide(&state, Some(&rc), &antigo, &HashSet::new()).is_err());
        let novo_host = origem(Some("local"), "mysql://root@192.0.2.10:3398");
        assert_eq!(decide(&state, Some(&rc), &novo_host, &HashSet::new()), Ok(Acesso::Pedir));
        // o alias passa a outra porta (mesmo usuário e host): o mesmo
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3399/demo");
        assert!(decide(&state, Some(&rc), &antigo, &HashSet::new()).is_err());
        let nova_porta = origem(Some("local"), "mysql://root@127.0.0.1:3399");
        assert_eq!(decide(&state, Some(&rc), &nova_porta, &HashSet::new()), Ok(Acesso::Pedir));
    }

    #[test]
    fn conceder_mantem_o_que_ja_estava_gravado() {
        let d = dir("concede-mantem");
        let state = d.join("state.json");
        // a sessão e a marca de Produção de outra conexão já gravadas antes da permissão
        let sessao = Session { alias: "prod".into(), ..Default::default() };
        state_file::save_session(&state, &sessao).unwrap();
        state_file::set_protection(&state, None, "prod", false, Environment::Production).unwrap();
        grant(&state, "local", DONO).unwrap();
        let doc = state_file::load(&state);
        assert_eq!(state_file::load_session(&state).alias, "prod");
        assert_eq!(state_file::environments(&doc).get("prod"), Some(&Environment::Production));
        assert_eq!(grants(&doc), vec![Grant { alias: "local".into(), owner: DONO.into() }]);
    }

    #[test]
    fn dono_com_tunel_inclui_o_via() {
        let direta = ConnInfo::from_url("mysql://ana@127.0.0.1:3306/x").unwrap();
        assert_eq!(dono(&direta), "ana@127.0.0.1:3306");
        let via = ConnInfo::from_url("mysql://ana@127.0.0.1:3306/x?ssh_host=bastion-a").unwrap();
        assert_eq!(dono(&via), "ana@127.0.0.1:3306 via bastion-a");
        assert_eq!(AskOrigin::new(None, &via).owner, "ana@127.0.0.1:3306 via bastion-a");
    }

    #[test]
    fn sessao_permissao_de_um_caminho_nao_vale_no_outro() {
        let d = dir("sessao-tunel");
        let state = d.join("state.json");
        let direta = origem(None, "mysql://ana@127.0.0.1:3306/x");
        let via_a = origem(None, "mysql://ana@127.0.0.1:3306/x?ssh_host=bastion-a");
        let via_b = origem(None, "mysql://ana@127.0.0.1:3306/x?ssh_host=bastion-b");
        // a permissão da conexão direta não vale pelo túnel, e o contrário também não vale
        let mut sessao = HashSet::new();
        sessao.insert(direta.owner.clone());
        assert_eq!(decide(&state, None, &direta, &sessao), Ok(Acesso::Permitida));
        assert_eq!(decide(&state, None, &via_a, &sessao), Ok(Acesso::Pedir));
        let mut so_tunel = HashSet::new();
        so_tunel.insert(via_a.owner.clone());
        assert_eq!(decide(&state, None, &direta, &so_tunel), Ok(Acesso::Pedir));
        // permissão pelo túnel A não vale pelo B, e vale pelo A
        assert_eq!(decide(&state, None, &via_b, &so_tunel), Ok(Acesso::Pedir));
        assert_eq!(decide(&state, None, &via_a, &so_tunel), Ok(Acesso::Permitida));
        // o mesmo vale com host remoto: direto e pelo túnel são caminhos diferentes
        let remoto = origem(None, "mysql://ana@db.exemplo:3306/x");
        let remoto_via = origem(None, "mysql://ana@db.exemplo:3306/x?ssh_host=bastion-a");
        sessao.insert(remoto.owner.clone());
        assert_eq!(decide(&state, None, &remoto, &sessao), Ok(Acesso::Permitida));
        assert_eq!(decide(&state, None, &remoto_via, &sessao), Ok(Acesso::Pedir));
    }

    #[test]
    fn alias_salvo_permissao_de_um_caminho_nao_vale_no_outro() {
        let d = dir("alias-tunel");
        // o mesmo alias `local` em três caminhos: direto, túnel A e túnel B (dado sintético). Só o caminho
        // muda; o alias e o servidor são os mesmos, então quem separa é o dono com o túnel.
        let caminhos = ["", "?ssh_host=bastion-a", "?ssh_host=bastion-b"];
        let none = HashSet::new();
        for (i, concedido) in caminhos.into_iter().enumerate() {
            let state = d.join(format!("state-{i}.json"));
            let dono = origem(Some("local"), &format!("mysql://root@127.0.0.1:3306/demo{concedido}")).owner;
            grant(&state, "local", &dono).unwrap();
            for atual in caminhos {
                let rc = myclirc(&d, &format!("root:segredo@127.0.0.1:3306/demo{atual}"));
                let agora = origem(Some("local"), &format!("mysql://root@127.0.0.1:3306/demo{atual}"));
                let esperado = if concedido == atual { Acesso::Permitida } else { Acesso::Pedir };
                assert_eq!(
                    decide(&state, Some(&rc), &agora, &none),
                    Ok(esperado),
                    "concedido {concedido:?}, agora {atual:?}"
                );
            }
        }
    }

    #[test]
    fn alias_repontado_para_outro_tunel_perde_a_permissao() {
        let d = dir("repontado-tunel");
        let state = d.join("state.json");
        let via_a = origem(Some("via"), "mysql://root@127.0.0.1:3306/demo?ssh_host=bastion-a");
        grant(&state, "via", &via_a.owner).unwrap();
        // o alias `via` passa a usar o bastion-b: pelo A recusa, e pelo B pede de novo (não herda a permissão)
        let rc = d.join("myclirc");
        fs::write(&rc, "[alias_dsn]\nvia = mysql://root:segredo@127.0.0.1:3306/demo?ssh_host=bastion-b\n").unwrap();
        assert!(decide(&state, Some(&rc), &via_a, &HashSet::new()).is_err());
        let via_b = origem(Some("via"), "mysql://root@127.0.0.1:3306/demo?ssh_host=bastion-b");
        assert_eq!(decide(&state, Some(&rc), &via_b, &HashSet::new()), Ok(Acesso::Pedir));
    }

    #[test]
    fn dono_sem_tunel_segue_igual_e_a_permissao_antiga_vale() {
        let d = dir("sem-tunel-antigo");
        let state = d.join("state.json");
        let rc = myclirc(&d, "root:segredo@127.0.0.1:3306/demo");
        // permissão gravada com o dono `usuário@host:porta`, como antes do túnel entrar no dono
        grant(&state, "local", "root@127.0.0.1:3306").unwrap();
        let direta = origem(Some("local"), "mysql://root@127.0.0.1:3306");
        assert_eq!(direta.owner, "root@127.0.0.1:3306");
        assert_eq!(decide(&state, Some(&rc), &direta, &HashSet::new()), Ok(Acesso::Permitida));
    }
}
