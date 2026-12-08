//! Assistente de IA do my-gui (#40), começando pelo "Corrigir com IA" no erro do MySQL.
//!
//! - **Desligado até configurar**: sem variável de ambiente não há botão, rede nem custo.
//! - **Só o schema sai daqui**: nomes e tipos das colunas das tabelas citadas, o SQL e a
//!   mensagem de erro. Linhas de resultado nunca são enviadas.
//! - **HTTPS direto** (API Messages da Anthropic, ou endpoint compatível com OpenAI / Ollama
//!   local), com streaming; sem SDK. A resposta só vira sugestão: nada é executado sozinho.
mod client;
mod config;
mod context;
mod prompt;
mod sse;

pub use client::{AiError, request_body, stream};
pub use config::{Config, ConfigError, Provider};
pub use context::{MAX_SCHEMA_BYTES, TableSchema, cited_tables, schema_text};
pub use prompt::{Prompt, extract_sql, fix_error, server_error_code};
pub use sse::{Event, parse_data};
