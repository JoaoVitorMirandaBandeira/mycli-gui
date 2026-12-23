//! Assistente de IA do my-gui (#40), começando pelo "Corrigir com IA" no erro do MySQL.
//!
//! - **Desligado até configurar**: sem configuração não há botão, rede, processo nem custo.
//! - **Só o schema sai daqui**: nomes e tipos das colunas das tabelas citadas, o SQL e a
//!   mensagem de erro. Linhas de resultado nunca são enviadas.
//! - **Claude local (CLI) ou HTTPS direto** (API Messages da Anthropic, ou endpoint compatível
//!   com OpenAI / Ollama local), com streaming; sem SDK. A resposta só vira sugestão: nada é
//!   executado sozinho.
pub mod claude_mcp;
mod cli;
mod client;
mod config;
mod context;
mod plan;
mod prompt;
mod sse;

pub use cli::{
    Cancel, CliEvent, claude_args, cli_args, close_all, codex_args, gemini_args, parse_codex_stream_json_line,
    parse_gemini_stream_json_line, parse_stream_json_line,
};
pub use client::{AiError, request_body, stream, stream_plan};
pub use config::{
    ANTHROPIC_MODEL, ANTHROPIC_URL, AiSettings, Config, ConfigError, GEMINI_MODEL, GEMINI_URL, OLLAMA_URL, Provider,
    ProviderChoice, allowed_url, detect_claude_cli, detect_claude_cli_with, detect_cli, detect_cli_with,
};
pub use context::{MAX_SCHEMA_BYTES, TableSchema, cited_tables, schema_text, selected_context};
pub use plan::{MAX_PLAN_SQL_BYTES, PlanAdvice, analyze_plan, plan_advice, plan_tables};
pub use prompt::{
    DocumentationError, Prompt, context_preview, document_table, explain_query, extract_sql, fix_error,
    server_error_code, table_comments, text_to_sql,
};
pub use sse::{Event, parse_data};
