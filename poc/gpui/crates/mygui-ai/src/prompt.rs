//! Os pedidos ao modelo e a leitura da resposta.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub system: String,
    pub user: String,
}

const SYSTEM_FIX: &str = "Você é o assistente de SQL do my-gui, um cliente MySQL/MariaDB. \
Responda em português do Brasil, de forma curta. \
Primeiro explique a causa do erro em uma ou duas frases. \
Depois dê a instrução corrigida inteira num único bloco ```sql. \
Use só tabelas e colunas do schema informado; se faltar informação para corrigir, diga o que falta em vez de inventar. \
Não mude o que a instrução faz além do necessário para corrigir o erro.";

/// "Corrigir com IA": o SQL que falhou, a mensagem do servidor e o schema das tabelas citadas.
pub fn fix_error(sql: &str, error: &str, server: &str, schema: &str) -> Prompt {
    let mut user = String::new();
    if !server.is_empty() {
        user.push_str(&format!("Servidor: {server}\n\n"));
    }
    user.push_str(&format!("Instrução:\n```sql\n{}\n```\n\nErro do servidor:\n{}\n", sql.trim(), error.trim()));
    if schema.trim().is_empty() {
        user.push_str("\nSchema: nenhuma tabela conhecida foi citada.\n");
    } else {
        user.push_str(&format!("\nSchema das tabelas citadas (coluna tipo):\n{schema}"));
    }
    Prompt { system: SYSTEM_FIX.into(), user }
}

/// O código de um erro do servidor (`ERROR 1054 (42S22): …`, como o driver formata), em qualquer
/// ponto do texto (o script põe "Comando n de m:" na frente). Erros de conexão ou do próprio app
/// não têm: para eles a IA não ajuda.
pub fn server_error_code(text: &str) -> Option<u16> {
    text.match_indices("ERROR ").find_map(|(at, _)| {
        let rest = &text[at + 6..];
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        rest[digits..].starts_with(" (").then(|| rest[..digits].parse().ok()).flatten()
    })
}

/// O SQL do último bloco ```sql (ou ``` sem linguagem) da resposta; `None` sem bloco.
pub fn extract_sql(text: &str) -> Option<String> {
    let mut found = None;
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let (lang, body) = after.split_once('\n')?;
        let Some(end) = body.find("```") else { break };
        let lang = lang.trim().to_ascii_lowercase();
        if lang.is_empty() || matches!(lang.as_str(), "sql" | "mysql" | "mariadb") {
            let sql = body[..end].trim();
            if !sql.is_empty() {
                found = Some(sql.to_string());
            }
        }
        rest = &body[end + 3..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pedido_de_correcao_leva_sql_erro_e_schema() {
        let p = fix_error(" SELEC 1 ", "ERROR 1064 (42000): erro de sintaxe", "MySQL 8.0.36", "t(id int)\n");
        assert!(p.system.contains("```sql"));
        assert_eq!(
            p.user,
            "Servidor: MySQL 8.0.36\n\nInstrução:\n```sql\nSELEC 1\n```\n\nErro do servidor:\nERROR 1064 (42000): erro de sintaxe\n\nSchema das tabelas citadas (coluna tipo):\nt(id int)\n"
        );
        assert!(fix_error("x", "y", "", "").user.ends_with("Schema: nenhuma tabela conhecida foi citada.\n"));
    }

    #[test]
    fn codigo_do_erro_do_servidor() {
        assert_eq!(server_error_code("ERROR 1054 (42S22): Unknown column 'x'"), Some(1054));
        assert_eq!(server_error_code("Comando 2 de 3: ERROR 1064 (42000): You have an error"), Some(1064));
        assert_eq!(server_error_code("DriverError { Could not connect to address }"), None);
        assert_eq!(server_error_code("ERROR (42000)"), None);
        assert_eq!(server_error_code("ERROR 12x"), None);
    }

    #[test]
    fn extrai_o_ultimo_bloco_sql() {
        let r = "A coluna não existe.\n```sql\nSELECT nome FROM t;\n```\nOu:\n```\nSELECT 2\n```\n";
        assert_eq!(extract_sql(r).as_deref(), Some("SELECT 2"));
        let r = "```python\nprint(1)\n```\n```SQL\nSELECT 1\n```";
        assert_eq!(extract_sql(r).as_deref(), Some("SELECT 1"));
        assert_eq!(extract_sql("sem bloco"), None);
        assert_eq!(extract_sql("```sql\nSELECT 1"), None);
    }
}
