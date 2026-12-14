//! Exportação do resultado, como o botão CSV da v1: `;` entre colunas, tudo entre aspas, NULL
//! vazio, CRLF entre linhas e BOM no começo (o Excel abre com os acentos certos).

/// `rows`: as linhas na ordem da grade (depois do filtro); `None` é NULL.
pub fn csv<'a, R, C>(columns: &[String], rows: R) -> String
where
    R: IntoIterator<Item = C>,
    C: IntoIterator<Item = Option<&'a str>>,
{
    let quote = |v: Option<&str>| v.map_or_else(String::new, |v| format!("\"{}\"", v.replace('"', "\"\"")));
    let mut lines = vec![columns.iter().map(|c| quote(Some(c))).collect::<Vec<_>>().join(";")];
    lines.extend(rows.into_iter().map(|row| row.into_iter().map(quote).collect::<Vec<_>>().join(";")));
    format!("\u{feff}{}", lines.join("\r\n"))
}

/// Formatos para copiar ou salvar o resultado (#32).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// CSV compatível com o botão da v1 (UTF-8 com BOM).
    Csv,
    /// Tabulação entre colunas: cola direto no Excel/Sheets.
    Tsv,
    /// Array de objetos, um por linha.
    Json,
    /// Um objeto JSON por linha.
    Ndjson,
    /// Tabela Markdown (PR, Slack).
    Markdown,
    /// `INSERT INTO` em lotes de [`INSERT_BATCH`] linhas.
    Insert,
    /// `IN (…)` com os valores distintos de uma coluna (NULL fica de fora).
    InList,
}

impl Format {
    pub const ALL: [Format; 7] =
        [Format::Csv, Format::Tsv, Format::Json, Format::Ndjson, Format::Markdown, Format::Insert, Format::InList];

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Tsv => "TSV (Excel/Sheets)",
            Format::Json => "JSON (array)",
            Format::Ndjson => "NDJSON (um por linha)",
            Format::Markdown => "Markdown",
            Format::Insert => "INSERT SQL",
            Format::InList => "Lista IN (…) da coluna",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Tsv => "tsv",
            Format::Json => "json",
            Format::Ndjson => "ndjson",
            Format::Markdown => "md",
            Format::Insert | Format::InList => "sql",
        }
    }
}

/// Linhas por `INSERT` (um pacote de tamanho razoável para o `max_allowed_packet`).
pub const INSERT_BATCH: usize = 500;

/// O que "Copiar como" leva: colunas, quais são numéricas, linhas na ordem da grade (`None` é
/// NULL), a tabela do `INSERT` e a coluna da lista `IN`.
pub struct Sheet<'a> {
    pub columns: &'a [String],
    pub numeric: &'a [bool],
    pub rows: &'a [Vec<Option<&'a str>>],
    pub table: &'a str,
    pub column: usize,
}

/// Texto do resultado em `format`.
pub fn render(format: Format, s: &Sheet) -> String {
    match format {
        Format::Csv => csv(s.columns, s.rows.iter().map(|r| r.iter().copied())),
        Format::Tsv => tsv(s),
        Format::Json => {
            let objs: Vec<String> = s.rows.iter().map(|r| json_object(s, r)).collect();
            if objs.is_empty() { "[]".into() } else { format!("[\n  {}\n]", objs.join(",\n  ")) }
        }
        Format::Ndjson => s.rows.iter().map(|r| json_object(s, r)).collect::<Vec<_>>().join("\n"),
        Format::Markdown => markdown(s),
        Format::Insert => insert(s),
        Format::InList => in_list(s),
    }
}

fn tsv(s: &Sheet) -> String {
    // como o Excel copia: aspas só quando o valor tem tabulação, quebra de linha ou aspas
    let field = |v: &str| {
        if v.contains(['\t', '\n', '\r', '"']) { format!("\"{}\"", v.replace('"', "\"\"")) } else { v.to_string() }
    };
    let mut lines = vec![s.columns.iter().map(|c| field(c)).collect::<Vec<_>>().join("\t")];
    lines.extend(
        s.rows.iter().map(|r| r.iter().map(|v| v.map_or_else(String::new, field)).collect::<Vec<_>>().join("\t")),
    );
    lines.join("\n")
}

fn is_number(v: &str, numeric: bool) -> bool {
    numeric && v.parse::<f64>().is_ok_and(f64::is_finite)
}

fn json_object(s: &Sheet, row: &[Option<&str>]) -> String {
    let fields: Vec<String> = s
        .columns
        .iter()
        .zip(row)
        .enumerate()
        .map(|(c, (name, v))| {
            let value = match v {
                None => "null".to_string(),
                Some(v) if is_number(v, s.numeric.get(c).copied().unwrap_or(false)) => {
                    // número válido em JSON como está; `007`, `1.` e afins viram texto
                    v.parse::<serde_json::Number>()
                        .map_or_else(|_| serde_json::Value::from(*v).to_string(), |n| n.to_string())
                }
                Some(v) => serde_json::Value::from(*v).to_string(),
            };
            format!("{}: {value}", serde_json::Value::from(name.as_str()))
        })
        .collect();
    format!("{{{}}}", fields.join(", "))
}

fn markdown(s: &Sheet) -> String {
    let cell =
        |v: &str| v.replace('\\', "\\\\").replace('|', "\\|").replace("\r\n", "<br>").replace(['\n', '\r'], "<br>");
    let line = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
    let mut lines = vec![
        line(s.columns.iter().map(|c| cell(c)).collect()),
        line(s.numeric.iter().map(|&n| if n { "---:" } else { "---" }.to_string()).collect()),
    ];
    lines.extend(s.rows.iter().map(|r| line(r.iter().map(|v| v.map_or_else(|| "NULL".into(), cell)).collect())));
    lines.join("\n")
}

/// `` `nome` `` com crases dobradas por dentro.
fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// Literal SQL: número finito como está; texto com `'` dobrado; com `\` ou byte nulo, vai em
/// hexadecimal (`CONVERT(X'…' USING utf8mb4)`), seguro em qualquer `sql_mode`.
fn literal(v: Option<&str>, numeric: bool) -> String {
    match v {
        None => "NULL".into(),
        Some(v) if is_number(v, numeric) => v.to_string(),
        Some(v) if v.contains(['\\', '\0']) => {
            let hex: String = v.bytes().map(|b| format!("{b:02X}")).collect();
            format!("CONVERT(X'{hex}' USING utf8mb4)")
        }
        Some(v) => format!("'{}'", v.replace('\'', "''")),
    }
}

fn insert(s: &Sheet) -> String {
    let cols = s.columns.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", ");
    let table = s.table.split('.').map(ident).collect::<Vec<_>>().join(".");
    let tuple = |r: &Vec<Option<&str>>| {
        let vals: Vec<String> =
            r.iter().enumerate().map(|(c, v)| literal(*v, s.numeric.get(c).copied().unwrap_or(false))).collect();
        format!("({})", vals.join(", "))
    };
    s.rows
        .chunks(INSERT_BATCH)
        .map(|batch| {
            let values = batch.iter().map(tuple).collect::<Vec<_>>().join(",\n  ");
            format!("INSERT INTO {table} ({cols}) VALUES\n  {values};")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn in_list(s: &Sheet) -> String {
    let numeric = s.numeric.get(s.column).copied().unwrap_or(false);
    let mut seen = std::collections::HashSet::new();
    let values: Vec<String> = s
        .rows
        .iter()
        .filter_map(|r| r.get(s.column).copied().flatten())
        .filter(|v| seen.insert(*v))
        .map(|v| literal(Some(v), numeric))
        .collect();
    format!("IN ({})", values.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn como_a_v1() {
        let columns = ["id".to_string(), "nome".to_string()];
        let rows = [[Some("1"), Some("Ana \"A\"")], [Some("2"), None]];
        assert_eq!(csv(&columns, rows), "\u{feff}\"id\";\"nome\"\r\n\"1\";\"Ana \"\"A\"\"\"\r\n\"2\";");
    }

    fn sheet<'a>(columns: &'a [String], numeric: &'a [bool], rows: &'a [Vec<Option<&'a str>>]) -> Sheet<'a> {
        Sheet { columns, numeric, rows, table: "app.users", column: 0 }
    }

    fn cols() -> Vec<String> {
        vec!["id".into(), "nome".into()]
    }

    #[test]
    fn tsv_aspas_so_quando_precisa() {
        let c = cols();
        let rows = vec![vec![Some("1"), Some("Ana\tB")], vec![Some("2"), None]];
        let s = sheet(&c, &[true, false], &rows);
        assert_eq!(render(Format::Tsv, &s), "id\tnome\n1\t\"Ana\tB\"\n2\t");
    }

    #[test]
    fn json_numeros_null_e_ordem_das_colunas() {
        let c = cols();
        let rows = vec![vec![Some("1"), Some("Ana \"A\"")], vec![Some("007"), None]];
        let s = sheet(&c, &[true, false], &rows);
        assert_eq!(
            render(Format::Json, &s),
            "[\n  {\"id\": 1, \"nome\": \"Ana \\\"A\\\"\"},\n  {\"id\": \"007\", \"nome\": null}\n]"
        );
        assert_eq!(render(Format::Ndjson, &s).lines().count(), 2);
        assert_eq!(render(Format::Json, &sheet(&c, &[true, false], &[])), "[]");
    }

    #[test]
    fn markdown_escapa_barra_e_quebra() {
        let c = cols();
        let rows = vec![vec![Some("1"), Some("a|b\nc")], vec![Some("2"), None]];
        let s = sheet(&c, &[true, false], &rows);
        assert_eq!(render(Format::Markdown, &s), "| id | nome |\n| ---: | --- |\n| 1 | a\\|b<br>c |\n| 2 | NULL |");
    }

    #[test]
    fn insert_em_lotes_e_literais_seguros() {
        let c = cols();
        let rows = vec![vec![Some("1"), Some("O'Neil")], vec![Some("x"), Some("c:\\tmp")], vec![None, None]];
        let s = sheet(&c, &[true, false], &rows);
        assert_eq!(
            render(Format::Insert, &s),
            "INSERT INTO `app`.`users` (`id`, `nome`) VALUES\n  (1, 'O''Neil'),\n  ('x', CONVERT(X'633A5C746D70' USING utf8mb4)),\n  (NULL, NULL);"
        );
        let many: Vec<Vec<Option<&str>>> = (0..INSERT_BATCH + 1).map(|_| vec![Some("1"), None]).collect();
        assert_eq!(render(Format::Insert, &sheet(&c, &[true, false], &many)).matches("INSERT INTO").count(), 2);
    }

    #[test]
    fn lista_in_distinta_sem_null() {
        let c = cols();
        let rows =
            vec![vec![Some("1"), Some("a")], vec![Some("1"), None], vec![None, Some("b")], vec![Some("3"), Some("a")]];
        let mut s = sheet(&c, &[true, false], &rows);
        assert_eq!(render(Format::InList, &s), "IN (1, 3)");
        s.column = 1;
        assert_eq!(render(Format::InList, &s), "IN ('a', 'b')");
    }
}
