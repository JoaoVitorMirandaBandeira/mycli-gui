//! Atividade do MCP (#41): interpreta as linhas `mcp: …` do log da v2 para a tela "Ver atividade do
//! MCP". Só lê texto: o que vem do log é dado, nunca é executado, e nada aqui toca o banco.
//!
//! Formatos gravados por `mygui::mcp`, depois do carimbo e do nível:
//! - `mcp: <ferramenta> em '<conexão>'[ (<detalhe>)][: <sql>]`: aceita;
//! - `mcp: <ferramenta> RECUSADA em '<conexão>' (<motivo>)[: <sql>]`: recusada;
//! - `mcp: recusado…`: recusa sem ferramenta (logs antigos e estado ilegível).
//!
//! Linha que não segue nenhum desses formatos fica de fora.

/// Teto de itens devolvidos (os mais novos).
pub const MAX_ITEMS: usize = 200;

/// Ferramenta quando o log não diz qual.
pub const SEM_FERRAMENTA: &str = "—";

/// Uma chamada do MCP lida do log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// Carimbo UTC gravado no log (`AAAA-MM-DDTHH:MM:SSZ`).
    pub stamp: String,
    /// Ferramenta (`query`, `explain`, `open_in_my`…), ou [`SEM_FERRAMENTA`].
    pub tool: String,
    /// Conexão pedida; `None` quando a linha não traz uma.
    pub connection: Option<String>,
    /// `true` quando a chamada passou nas travas do MCP (não diz se a consulta deu certo).
    pub accepted: bool,
    /// Motivo da recusa ou detalhe do registro (ex.: o banco de `list_tables`).
    pub detail: Option<String>,
    /// SQL como o servidor o registrou (já cortado e sem senha).
    pub sql: Option<String>,
}

/// Interpreta uma linha do log; `None` quando ela não é uma chamada do MCP.
pub fn parse_line(line: &str) -> Option<Activity> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let (stamp, rest) = line.split_once(' ')?;
    if !is_stamp(stamp) {
        return None;
    }
    let (_level, message) = rest.split_once(' ')?;
    let body = message.strip_prefix("mcp: ")?;
    if let Some(reason) = body.strip_prefix("recusado") {
        return Some(Activity {
            stamp: stamp.to_string(),
            tool: SEM_FERRAMENTA.to_string(),
            connection: quoted(reason).map(str::to_string),
            accepted: false,
            detail: Some(reason.trim_start_matches([',', ':', ' '])).filter(|d| !d.is_empty()).map(str::to_string),
            sql: None,
        });
    }
    let (tool, after) = body.split_once(' ').unwrap_or((body, ""));
    if tool.is_empty() || !tool.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
        return None;
    }
    let (accepted, after) = match after.strip_prefix("RECUSADA ") {
        Some(rest) => (false, rest),
        None => (true, after),
    };
    if after.is_empty() {
        return Some(Activity {
            stamp: stamp.to_string(),
            tool: tool.to_string(),
            connection: None,
            accepted,
            detail: None,
            sql: None,
        });
    }
    let after = after.strip_prefix("em '")?;
    let close = after.find('\'')?;
    let rest = &after[close + 1..];
    let (detail, rest) = match split_detail(rest) {
        Some((detail, rest)) => (Some(detail), rest),
        None => (None, rest),
    };
    Some(Activity {
        stamp: stamp.to_string(),
        tool: tool.to_string(),
        connection: Some(after[..close].to_string()),
        accepted,
        detail,
        sql: rest.strip_prefix(": ").map(str::to_string),
    })
}

/// As linhas de um ou mais arquivos do log, na ordem em que foram lidas (o `.1` antes do atual),
/// devolvidas mais novas primeiro e com teto de [`MAX_ITEMS`]. Dois processos gravam no mesmo log e
/// rotacionam em momentos diferentes, então o carimbo manda; empates seguem a ordem inversa de gravação.
pub fn newest_first<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Activity> {
    let mut items: Vec<Activity> = lines.into_iter().filter_map(parse_line).collect();
    items.reverse();
    items.sort_by(|a, b| b.stamp.cmp(&a.stamp));
    items.truncate(MAX_ITEMS);
    items
}

/// `text` em no máximo `max` caracteres (não bytes), com `…` quando corta.
pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max { text.to_string() } else { text.chars().take(max).chain(['…']).collect() }
}

/// `AAAA-MM-DDTHH:MM:SSZ`.
fn is_stamp(s: &str) -> bool {
    s.len() == 20
        && s.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            10 => c == b'T',
            13 | 16 => c == b':',
            19 => c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

/// O texto entre a primeira aspa simples e a seguinte, se houver.
fn quoted(text: &str) -> Option<&str> {
    let start = text.find('\'')? + 1;
    let len = text[start..].find('\'')?;
    Some(&text[start..start + len])
}

/// `" (texto)"` no começo de `rest`: o texto entre os parênteses (que podem vir aninhados) e o
/// que vem depois do fecha-parênteses. Sem fecha-parênteses, não há detalhe.
fn split_detail(rest: &str) -> Option<(String, &str)> {
    let inner = rest.strip_prefix(" (")?;
    let mut depth = 1usize;
    for (i, c) in inner.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((inner[..i].to_string(), &inner[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "2026-12-22T10:00:00Z";

    #[test]
    fn chamada_aceita_com_sql_que_parece_recusa() {
        let a = parse_line(&format!("{T} INFO mcp: query em 'local': SELECT 'RECUSADA (x): y' FROM t")).unwrap();
        assert_eq!(a.tool, "query");
        assert_eq!(a.connection.as_deref(), Some("local"));
        assert!(a.accepted);
        assert_eq!(a.detail, None);
        assert_eq!(a.sql.as_deref(), Some("SELECT 'RECUSADA (x): y' FROM t"));
    }

    #[test]
    fn recusa_traz_motivo_com_parenteses_aninhados() {
        let a =
            parse_line(&format!("{T} WARN mcp: query RECUSADA em 'local' (conexão 'a' (salvas: b, c)): DELETE FROM t"))
                .unwrap();
        assert!(!a.accepted);
        assert_eq!(a.detail.as_deref(), Some("conexão 'a' (salvas: b, c)"));
        assert_eq!(a.sql.as_deref(), Some("DELETE FROM t"));
    }

    #[test]
    fn open_in_my_com_detalhe_e_sql_com_unicode() {
        let a = parse_line(&format!("{T} INFO mcp: open_in_my em 'lojá' (aba nova, sem executar): SELECT 'ação 🙂'"))
            .unwrap();
        assert_eq!((a.tool.as_str(), a.connection.as_deref(), a.accepted), ("open_in_my", Some("lojá"), true));
        assert_eq!(a.detail.as_deref(), Some("aba nova, sem executar"));
        assert_eq!(a.sql.as_deref(), Some("SELECT 'ação 🙂'"));
    }

    #[test]
    fn list_tables_registra_o_banco_sem_sql() {
        let a = parse_line(&format!("{T} INFO mcp: list_tables em 'local' (demo)")).unwrap();
        assert_eq!((a.tool.as_str(), a.accepted), ("list_tables", true));
        assert_eq!(a.detail.as_deref(), Some("demo"));
        assert_eq!(a.sql, None);
    }

    #[test]
    fn list_connections_sem_conexao_e_com_retorno_de_carro() {
        let a = parse_line(&format!("{T} INFO mcp: list_connections\r")).unwrap();
        assert_eq!((a.tool.as_str(), a.connection, a.accepted), ("list_connections", None, true));
    }

    #[test]
    fn recusas_antigas_sem_ferramenta() {
        let a = parse_line(&format!("{T} WARN mcp: recusado: '{}' é de Produção", "prod")).unwrap();
        assert_eq!(a.tool, SEM_FERRAMENTA);
        assert!(!a.accepted);
        assert_eq!(a.connection.as_deref(), Some("prod"));
        let b = parse_line(&format!("{T} ERROR mcp: recusado, estado ilegível: falta a permissão")).unwrap();
        assert_eq!(b.connection, None);
        assert_eq!(b.detail.as_deref(), Some("estado ilegível: falta a permissão"));
    }

    #[test]
    fn linhas_que_nao_sao_chamadas_do_mcp_ficam_de_fora() {
        let fora = [
            String::new(),
            "lixo".to_string(),
            format!("{T} INFO my-gui 0.1 iniciando"),
            format!("{T} INFO modo MCP: entrada fechada"),
            "2026-12-22 10:00".to_string(),
            "10:00:00Z INFO mcp: query em 'x': SELECT 1".to_string(),
            format!("{T} INFO mcp: "),
            format!("{T} INFO mcp: Query em 'x'"),
            format!("{T} INFO mcp: query sem conexão"),
            format!("{T} INFO mcp: query em 'x"),
        ];
        for line in &fora {
            assert_eq!(parse_line(line), None, "{line:?}");
        }
    }

    #[test]
    fn linha_cortada_no_meio_ainda_nao_vira_erro() {
        // um corte no meio do detalhe não tem fecha-parênteses: sai sem detalhe e sem SQL
        let a = parse_line(&format!("{T} INFO mcp: query em 'x' (sem fechar: SELECT 1")).unwrap();
        assert_eq!((a.detail, a.sql), (None, None));
    }

    #[test]
    fn corta_por_caractere() {
        assert_eq!(clip("ação🙂xyz", 5), "ação🙂…");
        assert_eq!(clip("curto", 10), "curto");
        assert_eq!(clip("ação", 3), "açã…");
    }

    #[test]
    fn ordena_pelo_carimbo_entre_arquivos() {
        // o `.1` pode ter linhas mais novas que o atual: outro processo continuou gravando nele
        let rotated = [
            "2026-12-22T09:00:00Z INFO mcp: list_connections".to_string(),
            "2026-12-22T11:00:00Z INFO mcp: query em 'a': SELECT 1".to_string(),
        ];
        let current = [
            "2026-12-22T10:00:00Z INFO mcp: list_connections".to_string(),
            "2026-12-22T10:00:00Z INFO mcp: query em 'b': SELECT 2".to_string(),
        ];
        let got = newest_first(rotated.iter().chain(current.iter()).map(String::as_str));
        let ordem: Vec<(&str, Option<&str>)> = got.iter().map(|a| (a.tool.as_str(), a.connection.as_deref())).collect();
        assert_eq!(
            ordem,
            vec![("query", Some("a")), ("query", Some("b")), ("list_connections", None), ("list_connections", None),]
        );
    }

    #[test]
    fn devolve_no_maximo_o_teto_de_itens() {
        let linhas: Vec<String> =
            (0..MAX_ITEMS + 50).map(|i| format!("{T} INFO mcp: query em 'x': SELECT {i}")).collect();
        assert_eq!(newest_first(linhas.iter().map(String::as_str)).len(), MAX_ITEMS);
    }
}
