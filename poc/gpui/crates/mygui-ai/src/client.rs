//! A chamada de IA com streaming (HTTPS direto ou Claude CLI local), numa thread de fundo de
//! quem chama. Cancelar (`cancel`) fecha a conexão ou encerra o processo filho na hora; nada fica
//! órfão.
use std::io::{BufRead as _, BufReader, Read as _};
use std::time::Duration;

use serde_json::{Value, json};

use crate::cli::{Cancel, stream_cli};
use crate::sse::{Event, parse_data};
use crate::{Config, Prompt, Provider};

/// Versão da API Messages enviada no cabeçalho `anthropic-version`.
const ANTHROPIC_VERSION: &str = "2026-10-21";
/// Recusa por política no modelo principal: a própria API refaz com o modelo reserva.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const MAX_TOKENS: u32 = 16_000;
/// Teto do texto recebido (uma resposta normal tem poucos KB).
pub(crate) const MAX_TEXT: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AiError {
    #[error("o servidor de IA respondeu HTTP {0}: {1}")]
    Http(u16, String),
    #[error("sem conexão com o servidor de IA: {0}")]
    Network(String),
    #[error("falha no CLI de IA: {0}")]
    Cli(String),
    #[error("o modelo recusou o pedido")]
    Refused,
    #[error("cancelado")]
    Cancelled,
    #[error("{0}")]
    Server(String),
    /// Recusa antes de enviar (provedor sem garantia, ou permissão que não vale): a mensagem vai à tela.
    #[error("{0}")]
    Recusado(String),
    #[error("a resposta passou do tamanho máximo")]
    TooLarge,
}

/// Modelos atuais da Anthropic que aceitam `fallbacks: "default"` e `output_config.effort`.
fn modern_claude(model: &str) -> bool {
    matches!(model, "claude-opus-5-5" | "claude-opus-5" | "claude-sonnet-5-5") || model.starts_with("claude-fable-5")
}

/// O corpo do pedido, já com `stream: true` (para provedores HTTP).
pub fn request_body(cfg: &Config, prompt: &Prompt) -> Value {
    match cfg.provider {
        Provider::Anthropic => {
            let mut body = json!({
                "model": cfg.model,
                "max_tokens": MAX_TOKENS,
                "stream": true,
                "system": prompt.system,
                "messages": [{"role": "user", "content": prompt.user}],
            });
            if modern_claude(&cfg.model) {
                // corrigir um erro de SQL é tarefa curta: esforço baixo responde mais rápido
                body["output_config"] = json!({"effort": "low"});
                if cfg.is_official_anthropic() {
                    body["fallbacks"] = json!("default");
                }
            }
            body
        }
        Provider::OpenAi | Provider::Ollama | Provider::Gemini => json!({
            "model": cfg.model,
            "stream": true,
            "messages": [
                {"role": "system", "content": prompt.system},
                {"role": "user", "content": prompt.user},
            ],
        }),
        Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli => Value::Null,
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        // entre um pedaço e outro do stream
        .timeout_read(Duration::from_secs(120))
        .timeout_write(Duration::from_secs(30))
        // a chave não segue redirecionamento para outro host
        .redirects(0)
        .build()
}

/// No plano, provedores CLI só entram quando há um modo dedicado sem ferramentas.
pub fn stream_plan(
    cfg: &Config,
    prompt: &Prompt,
    cancel: &Cancel,
    on_text: impl FnMut(&str),
) -> Result<String, AiError> {
    match cfg.provider {
        Provider::ClaudeCli => stream_cli(cfg, prompt, cancel, true, on_text),
        Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli => {
            Err(AiError::Server("Selecione Claude local, um provedor por API ou Ollama para analisar o plano.".into()))
        }
        _ => stream(cfg, prompt, cancel, on_text),
    }
}

/// Se "Perguntar ao resultado" pode mandar linhas a este provedor. Codex, Gemini e Grok CLI não garantem o
/// modo sem ferramentas nem sessão não gravada (só o Claude local tem o modo de `stream_plan`): recusam.
pub fn permite_linhas(provider: Provider) -> bool {
    recusa_linhas(provider).is_none()
}

/// A mensagem de recusa de "Perguntar ao resultado" para este provedor, se ele não recebe linhas.
pub fn recusa_linhas(provider: Provider) -> Option<String> {
    if matches!(provider, Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli) {
        return Some(format!(
            "Perguntar ao resultado não usa {}: esse CLI não garante o modo sem ferramentas. Use Claude local, um provedor por API ou Ollama.",
            provider.label()
        ));
    }
    None
}

/// O envio de "Perguntar ao resultado": com o modo de `stream_plan` (Claude local sem ferramentas nem MCP).
/// Provedor que `permite_linhas` recusa não abre processo nem conexão.
pub fn stream_com_linhas(
    cfg: &Config,
    prompt: &Prompt,
    cancel: &Cancel,
    on_text: impl FnMut(&str),
) -> Result<String, AiError> {
    if let Some(motivo) = recusa_linhas(cfg.provider) {
        return Err(AiError::Recusado(motivo));
    }
    stream_plan(cfg, prompt, cancel, on_text)
}

/// Envia `prompt` e chama `on_text` a cada pedaço da resposta. Devolve o texto inteiro.
pub fn stream(
    cfg: &Config,
    prompt: &Prompt,
    cancel: &Cancel,
    mut on_text: impl FnMut(&str),
) -> Result<String, AiError> {
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    if cfg.provider.is_cli() {
        return stream_cli(cfg, prompt, cancel, false, on_text);
    }
    let mut req = agent().post(&cfg.url).set("content-type", "application/json").set("accept", "text/event-stream");
    match cfg.provider {
        Provider::Anthropic => {
            req = req.set("anthropic-version", ANTHROPIC_VERSION);
            if let Some(key) = cfg.key() {
                req = req.set("x-api-key", key);
            }
            if cfg.is_official_anthropic() && modern_claude(&cfg.model) {
                req = req.set("anthropic-beta", FALLBACK_BETA);
            }
        }
        Provider::OpenAi | Provider::Ollama | Provider::Gemini => {
            if let Some(key) = cfg.key() {
                req = req.set("authorization", &format!("Bearer {key}"));
            }
        }
        Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli => unreachable!(),
    }
    let resp = match req.send_string(&request_body(cfg, prompt).to_string()) {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => return Err(AiError::Http(code, error_message(r))),
        Err(ureq::Error::Transport(t)) => return Err(AiError::Network(t.to_string())),
    };
    let mut text = String::new();
    let reader = BufReader::new(resp.into_reader());
    for line in reader.lines() {
        if cancel.is_cancelled() {
            return Err(AiError::Cancelled);
        }
        let line = line.map_err(|e| AiError::Network(e.to_string()))?;
        let Some(data) = line.strip_prefix("data:") else { continue };
        match parse_data(cfg.provider, data) {
            Event::Text(t) => {
                if text.len() + t.len() > MAX_TEXT {
                    return Err(AiError::TooLarge);
                }
                text.push_str(&t);
                on_text(&t);
            }
            Event::Done => break,
            Event::Refusal => return Err(AiError::Refused),
            Event::Error(e) => return Err(AiError::Server(e)),
            Event::Ignore => {}
        }
    }
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    Ok(text)
}

/// A mensagem de um erro HTTP (`error.message` no JSON), sem ler mais que 8 KB.
fn error_message(resp: ureq::Response) -> String {
    let mut body = String::new();
    _ = resp.into_reader().take(8 * 1024).read_to_string(&mut body);
    let parsed: Option<Value> = serde_json::from_str(&body).ok();
    let msg = parsed.as_ref().and_then(|v| {
        let e = &v["error"];
        e["message"].as_str().or_else(|| e.as_str()).map(str::to_string)
    });
    msg.unwrap_or_else(|| body.chars().take(300).collect::<String>().trim().to_string())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn cfg(pairs: &[(&str, &str)]) -> Config {
        let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Config::from_vars(|k| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())).unwrap().unwrap()
    }

    /// Servidor HTTP de uma conexão só: devolve o pedido recebido (cabeçalhos e corpo).
    fn serve(status: &str, body: &str) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/v1/x", listener.local_addr().unwrap().port());
        let (status, body) = (status.to_string(), body.to_string());
        let handle = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let mut head = String::new();
            let mut len = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut req = vec![0; len];
            reader.read_exact(&mut req).unwrap();
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            s.write_all(resp.as_bytes()).unwrap();
            head + &String::from_utf8(req).unwrap()
        });
        (url, handle)
    }

    fn prompt() -> Prompt {
        Prompt { system: "sis".into(), user: "usr".into() }
    }

    /// O Grok não tem o modo sem ferramentas do plano nem o de "Perguntar ao resultado": as duas
    /// recusas acontecem antes de abrir processo (o script marcador não pode rodar).
    #[cfg(unix)]
    #[test]
    fn grok_recusado_no_plano_e_em_perguntar_ao_resultado() {
        use std::os::unix::fs::PermissionsExt as _;
        let _guard = crate::cli::CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mygui-ai-grok-recusa-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marcador = dir.join("executou.txt");
        let script = dir.join("grok_marcador.sh");
        std::fs::write(&script, format!("#!/bin/sh\necho executou > '{}'\n", marcador.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let caminho = script.to_string_lossy().into_owned();
        let cfg = Config::from_vars_with(
            |k| match k {
                "MYGUI_AI_PROVIDER" => Some("grok-cli".into()),
                "MYGUI_AI_CLI" => Some(caminho.clone()),
                _ => None,
            },
            |_, p| Some(std::path::PathBuf::from(p.unwrap_or("grok"))),
        )
        .unwrap()
        .unwrap();
        assert_eq!(cfg.provider, Provider::GrokCli);

        let plano = stream_plan(&cfg, &prompt(), &Cancel::new(), |_| {});
        assert!(matches!(plano, Err(AiError::Server(ref m)) if m.contains("analisar o plano")), "{plano:?}");
        let linhas = stream_com_linhas(&cfg, &prompt(), &Cancel::new(), |_| {});
        assert!(matches!(linhas, Err(AiError::Recusado(ref m)) if m.contains("Grok local (CLI)")), "{linhas:?}");
        assert!(!marcador.exists(), "o Grok rodou numa recusa");
        _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corpo_da_anthropic_oficial_tem_fallback_e_esforco() {
        let c = cfg(&[("ANTHROPIC_API_KEY", "k")]);
        let b = request_body(&c, &prompt());
        assert_eq!(b["model"], "claude-opus-5-5");
        assert_eq!(b["stream"], true);
        assert_eq!(b["system"], "sis");
        assert_eq!(b["messages"][0]["content"], "usr");
        assert_eq!(b["fallbacks"], "default");
        assert_eq!(b["output_config"]["effort"], "low");
        let c = cfg(&[("ANTHROPIC_API_KEY", "k"), ("MYGUI_AI_MODEL", "claude-haiku-4-5")]);
        let b = request_body(&c, &prompt());
        assert!(b.get("fallbacks").is_none() && b.get("output_config").is_none());
    }

    #[test]
    fn stream_da_anthropic() {
        let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n\
            event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Falta \"}}\n\n\
            event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"o T.\"}}\n\n\
            event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let (url, server) = serve("200 OK", sse);
        let c = cfg(&[("ANTHROPIC_API_KEY", "chave-teste"), ("MYGUI_AI_URL", &url)]);
        let mut parts = vec![];
        let text = stream(&c, &prompt(), &Cancel::new(), |t| parts.push(t.to_string())).unwrap();
        assert_eq!(text, "Falta o T.");
        assert_eq!(parts, ["Falta ", "o T."]);
        let req = server.join().unwrap().to_ascii_lowercase();
        assert!(req.contains("x-api-key: chave-teste"));
        assert!(req.contains("anthropic-version: 2026-10-21"));
        // endpoint que não é o oficial: sem o beta nem o campo de fallback
        assert!(!req.contains("anthropic-beta") && !req.contains("fallbacks"));
    }

    #[test]
    fn stream_do_ollama_sem_chave() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"SELECT \"}}]}\n\n\
            data: {\"choices\":[{\"delta\":{\"content\":\"1\"}}]}\n\ndata: [DONE]\n\n";
        let (url, server) = serve("200 OK", sse);
        let c = cfg(&[("MYGUI_AI_PROVIDER", "ollama"), ("MYGUI_AI_MODEL", "m"), ("MYGUI_AI_URL", &url)]);
        assert_eq!(stream(&c, &prompt(), &Cancel::new(), |_| {}).unwrap(), "SELECT 1");
        let req = server.join().unwrap().to_ascii_lowercase();
        assert!(!req.contains("authorization") && !req.contains("x-api-key"));
        assert!(req.contains("\"role\":\"system\""));
    }

    #[test]
    fn stream_do_openai_com_chave_opcional() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"SELECT 2\"}}]}\n\ndata: [DONE]\n\n";
        let (url, server) = serve("200 OK", sse);
        let c = cfg(&[
            ("MYGUI_AI_PROVIDER", "openai"),
            ("MYGUI_AI_MODEL", "gpt-4o-mini"),
            ("MYGUI_AI_URL", &url),
            ("MYGUI_AI_KEY", "sk-openai-segredo"),
        ]);
        assert!(!format!("{c:?}").contains("sk-openai-segredo"));
        assert_eq!(stream(&c, &prompt(), &Cancel::new(), |_| {}).unwrap(), "SELECT 2");
        let req = server.join().unwrap().to_ascii_lowercase();
        assert!(req.contains("authorization: bearer sk-openai-segredo"));
    }

    #[test]
    fn stream_do_gemini_com_chave() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"SELECT \"}}]}\n\n\
            data: {\"choices\":[{\"delta\":{\"content\":\"9\"}}]}\n\ndata: [DONE]\n\n";
        let (url, server) = serve("200 OK", sse);
        let c = cfg(&[("GEMINI_API_KEY", "AIza-segredo"), ("MYGUI_AI_URL", &url)]);
        assert_eq!(c.provider, Provider::Gemini);
        assert!(!format!("{c:?}").contains("AIza-segredo"));
        assert_eq!(stream(&c, &prompt(), &Cancel::new(), |_| {}).unwrap(), "SELECT 9");
        let req = server.join().unwrap().to_ascii_lowercase();
        assert!(req.contains("authorization: bearer aiza-segredo"));
    }

    /// "Ver contexto" mostra o mesmo texto que sai na rede: o corpo recebido traz o `Prompt` da prévia.
    #[test]
    fn contexto_mostrado_e_o_enviado() {
        let (url, server) = serve("200 OK", "data: {\"type\":\"message_stop\"}\n\n");
        let c = cfg(&[("ANTHROPIC_API_KEY", "chave-teste"), ("MYGUI_AI_URL", &url)]);
        let p = crate::prompt::explain_query("SELECT * FROM clientes", "clientes(id int)\n");
        let previa = crate::prompt::context_preview(&c, &p);
        stream(&c, &p, &Cancel::new(), |_| {}).unwrap();
        let req = server.join().unwrap();
        let corpo = req.split_once("\r\n\r\n").unwrap().1;
        let enviado: Value = serde_json::from_str(corpo).unwrap();
        assert_eq!(enviado["system"], p.system.as_str());
        assert_eq!(enviado["messages"][0]["content"], p.user.as_str());
        assert!(previa.contains(&p.system) && previa.contains(&p.user));
        assert!(previa.contains(c.host()));
        // a chave vai no cabeçalho, nunca na prévia nem no corpo
        assert!(!previa.contains("chave-teste") && !corpo.contains("chave-teste"));
    }

    #[test]
    fn erros_http_recusa_e_cancelamento() {
        let (url, server) = serve(
            "401 Unauthorized",
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
        );
        let c = cfg(&[("ANTHROPIC_API_KEY", "k"), ("MYGUI_AI_URL", &url)]);
        assert_eq!(stream(&c, &prompt(), &Cancel::new(), |_| {}), Err(AiError::Http(401, "invalid x-api-key".into())));
        server.join().unwrap();

        let (url, server) =
            serve("200 OK", "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"}}\n\n");
        let c = cfg(&[("ANTHROPIC_API_KEY", "k"), ("MYGUI_AI_URL", &url)]);
        assert_eq!(stream(&c, &prompt(), &Cancel::new(), |_| {}), Err(AiError::Refused));
        server.join().unwrap();

        // cancelado antes de começar: não abre rede
        let pre = Cancel::new();
        pre.cancel();
        assert_eq!(stream(&c, &prompt(), &pre, |_| {}), Err(AiError::Cancelled));

        // cancelado no meio do stream
        let (url, server) = serve(
            "200 OK",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"A\"}}\n\n\
             data: {\"type\":\"message_stop\"}\n\n",
        );
        let c = cfg(&[("ANTHROPIC_API_KEY", "k"), ("MYGUI_AI_URL", &url)]);
        let mid = Cancel::new();
        assert_eq!(stream(&c, &prompt(), &mid, |_| mid.cancel()), Err(AiError::Cancelled));
        server.join().unwrap();
    }
}
