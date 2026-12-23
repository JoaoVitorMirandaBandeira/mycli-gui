//! Os eventos do streaming (Server-Sent Events), linha `data:` a linha.
use serde_json::Value;

use crate::Provider;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Mais um pedaço do texto da resposta.
    Text(String),
    /// A resposta terminou.
    Done,
    /// O modelo recusou o pedido (`stop_reason: refusal`).
    Refusal,
    /// O servidor mandou um erro no meio do stream.
    Error(String),
    /// Evento sem texto (início, pensamento, uso de tokens…).
    Ignore,
}

/// Interpreta um objeto JSON no formato de eventos da API Messages da Anthropic.
pub(crate) fn parse_anthropic_value(v: &Value) -> Event {
    if let Some(err) = v.get("error") {
        let msg = err.get("message").and_then(Value::as_str).map_or_else(|| err.to_string(), str::to_string);
        return Event::Error(msg);
    }
    match v["type"].as_str() {
        Some("content_block_delta") if v["delta"]["type"] == "text_delta" => {
            Event::Text(v["delta"]["text"].as_str().unwrap_or_default().to_string())
        }
        Some("message_delta") if v["delta"]["stop_reason"] == "refusal" => Event::Refusal,
        Some("message_stop") => Event::Done,
        _ => Event::Ignore,
    }
}

/// Interpreta o conteúdo de uma linha `data:`.
pub fn parse_data(provider: Provider, data: &str) -> Event {
    let data = data.trim();
    if data == "[DONE]" {
        return Event::Done;
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else { return Event::Ignore };
    if let Some(err) = v.get("error") {
        let msg = err.get("message").and_then(Value::as_str).map_or_else(|| err.to_string(), str::to_string);
        return Event::Error(msg);
    }
    match provider {
        Provider::Anthropic => parse_anthropic_value(&v),
        Provider::OpenAi | Provider::Ollama | Provider::Gemini => match v["choices"][0]["delta"]["content"].as_str() {
            Some(t) if !t.is_empty() => Event::Text(t.to_string()),
            _ => Event::Ignore,
        },
        Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli => Event::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eventos_da_anthropic() {
        let a = |d| parse_data(Provider::Anthropic, d);
        assert_eq!(
            a(r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Olá"}}"#),
            Event::Text("Olá".into())
        );
        assert_eq!(
            a(r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":""}}"#),
            Event::Ignore
        );
        assert_eq!(a(r#"{"type":"message_delta","delta":{"stop_reason":"refusal"}}"#), Event::Refusal);
        assert_eq!(a(r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#), Event::Ignore);
        assert_eq!(a(r#"{"type":"message_stop"}"#), Event::Done);
        assert_eq!(
            a(r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#),
            Event::Error("Overloaded".into())
        );
        assert_eq!(a("lixo"), Event::Ignore);
    }

    #[test]
    fn eventos_compativeis_com_openai() {
        let o = |d| parse_data(Provider::Ollama, d);
        assert_eq!(o(r#"{"choices":[{"delta":{"content":"SELECT"}}]}"#), Event::Text("SELECT".into()));
        assert_eq!(o(r#"{"choices":[{"delta":{"role":"assistant"}}]}"#), Event::Ignore);
        assert_eq!(o(" [DONE]"), Event::Done);
    }
}
