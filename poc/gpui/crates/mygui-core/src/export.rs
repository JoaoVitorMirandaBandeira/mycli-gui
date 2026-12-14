//! Exportação do resultado, como o botão CSV da v1: `;` entre colunas, tudo entre aspas, NULL
//! vazio, CRLF entre linhas e BOM no começo (o Excel abre com os acentos certos).

use crate::sql::{Token, TokenKind, lex};
use std::collections::HashSet;
use std::io::{self, Write};

/// `rows`: as linhas na ordem da grade (depois do filtro); `None` é NULL.
pub fn csv<'a, R, C>(columns: &[String], rows: R) -> String
where
    R: IntoIterator<Item = C>,
    C: IntoIterator<Item = Option<&'a str>>,
{
    let mut lines = vec![fields(columns.iter().map(|c| Some(c.as_str())), ";", csv_field)];
    lines.extend(rows.into_iter().map(|row| fields(row.into_iter(), ";", csv_field)));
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
    /// Atualiza os registros pela chave primária.
    Update,
    /// `IN (…)` com os valores distintos de uma coluna (NULL fica de fora).
    InList,
}

impl Format {
    pub const ALL: [Format; 8] = [
        Format::Csv,
        Format::Tsv,
        Format::Json,
        Format::Ndjson,
        Format::Markdown,
        Format::Insert,
        Format::Update,
        Format::InList,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Tsv => "TSV (Excel/Sheets)",
            Format::Json => "JSON (array)",
            Format::Ndjson => "NDJSON (um por linha)",
            Format::Markdown => "Markdown",
            Format::Insert => "INSERT SQL",
            Format::Update => "UPDATE pela chave primária",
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
            Format::Insert | Format::Update | Format::InList => "sql",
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
    pub table: &'a str,
    pub column: usize,
}

pub struct UpdateSpec {
    pub db: String,
    pub table: String,
    pub keys: Vec<usize>,
    pub columns: Vec<usize>,
}

/// Serializa uma linha de cada vez. Quem deduplica fora da memória usa `distinct = false`.
pub struct Writer<'a, W> {
    out: W,
    format: Format,
    sheet: &'a Sheet<'a>,
    update: Option<&'a UpdateSpec>,
    seen: Option<HashSet<String>>,
    count: usize,
    insert_header: String,
}

impl<'a, W: Write> Writer<'a, W> {
    pub fn new(
        mut out: W,
        format: Format,
        sheet: &'a Sheet<'a>,
        update: Option<&'a UpdateSpec>,
        distinct: bool,
    ) -> io::Result<Self> {
        let mut insert_header = String::new();
        match format {
            Format::Csv => {
                write!(out, "\u{feff}{}", fields(sheet.columns.iter().map(|c| Some(c.as_str())), ";", csv_field))?
            }
            Format::Tsv => write!(out, "{}", fields(sheet.columns.iter().map(|c| Some(c.as_str())), "\t", tsv_field))?,
            Format::Json => write!(out, "[")?,
            Format::Markdown => {
                write!(
                    out,
                    "| {} |\n| {} |",
                    sheet.columns.iter().map(|c| markdown_cell(c)).collect::<Vec<_>>().join(" | "),
                    sheet.numeric.iter().map(|&n| if n { "---:" } else { "---" }).collect::<Vec<_>>().join(" | ")
                )?;
            }
            Format::Insert => {
                let table = insert_target(sheet.table)?;
                let cols = sheet.columns.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", ");
                insert_header = format!("INSERT INTO {table} ({cols}) VALUES");
            }
            Format::Update => {
                if !update.is_some_and(|spec| {
                    !spec.keys.is_empty()
                        && !spec.columns.is_empty()
                        && spec.keys.iter().chain(&spec.columns).all(|&i| i < sheet.columns.len())
                        && spec.columns.iter().all(|i| !spec.keys.contains(i))
                }) {
                    return Err(io::Error::other(
                        "UPDATE exige uma tabela com chave primária e colunas atualizáveis no resultado.",
                    ));
                }
            }
            Format::InList => write!(out, "IN (")?,
            Format::Ndjson => {}
        }
        Ok(Self { out, format, sheet, update, seen: distinct.then(HashSet::new), count: 0, insert_header })
    }

    fn literal(&self, value: Option<&str>, col: usize) -> String {
        literal(value, self.sheet.numeric.get(col).copied().unwrap_or(false))
    }

    pub fn row(&mut self, row: &[Option<&str>]) -> io::Result<()> {
        match self.format {
            Format::Csv => write!(self.out, "\r\n{}", fields(row.iter().copied(), ";", csv_field))?,
            Format::Tsv => write!(self.out, "\n{}", fields(row.iter().copied(), "\t", tsv_field))?,
            Format::Json | Format::Ndjson => {
                let separator = match (self.format, self.count) {
                    (Format::Json, 0) => "\n  ",
                    (Format::Json, _) => ",\n  ",
                    (_, 0) => "",
                    _ => "\n",
                };
                write!(self.out, "{separator}{}", json_object(self.sheet, row))?;
            }
            Format::Markdown => {
                let cells = row.iter().map(|v| v.map_or_else(|| "NULL".into(), markdown_cell)).collect::<Vec<_>>();
                write!(self.out, "\n| {} |", cells.join(" | "))?;
            }
            Format::Insert => {
                if self.count.is_multiple_of(INSERT_BATCH) {
                    if self.count != 0 {
                        writeln!(self.out, ";")?;
                    }
                    write!(self.out, "{}", self.insert_header)?;
                } else {
                    write!(self.out, ",")?;
                }
                let values = row.iter().enumerate().map(|(i, v)| self.literal(*v, i)).collect::<Vec<_>>();
                write!(self.out, "\n  ({})", values.join(", "))?;
            }
            Format::Update => {
                let spec = self.update.expect("UPDATE validado");
                let pair = |i: usize| -> io::Result<String> {
                    let value =
                        row.get(i).ok_or_else(|| io::Error::other("O resultado mudou durante a exportação."))?;
                    Ok(format!("{} = {}", ident(&self.sheet.columns[i]), self.literal(*value, i)))
                };
                if spec.keys.iter().any(|&i| row.get(i).is_none_or(Option::is_none)) {
                    return Err(io::Error::other("Chave primária ausente ou NULL no resultado."));
                }
                let set = spec.columns.iter().copied().map(pair).collect::<io::Result<Vec<_>>>()?.join(", ");
                let key = spec.keys.iter().copied().map(pair).collect::<io::Result<Vec<_>>>()?.join(" AND ");
                if self.count != 0 {
                    writeln!(self.out)?;
                }
                write!(self.out, "UPDATE {}.{} SET {set} WHERE {key};", ident(&spec.db), ident(&spec.table))?;
            }
            Format::InList => {
                let col = self.sheet.column;
                let Some(Some(value)) = row.get(col) else { return Ok(()) };
                if self.seen.as_mut().is_some_and(|seen| !seen.insert((*value).to_string())) {
                    return Ok(());
                }
                let separator = if self.count == 0 { "" } else { ", " };
                let value = self.literal(Some(value), col);
                write!(self.out, "{separator}{value}")?;
            }
        }
        self.count += 1;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        match self.format {
            Format::Json if self.count > 0 => write!(self.out, "\n]")?,
            Format::Json => write!(self.out, "]")?,
            Format::Insert if self.count > 0 => write!(self.out, ";")?,
            Format::InList => write!(self.out, ")")?,
            _ => {}
        }
        self.out.flush()?;
        Ok(self.out)
    }
}

fn fields<'a>(row: impl Iterator<Item = Option<&'a str>>, delimiter: &str, quote: fn(&str) -> String) -> String {
    row.map(|v| v.map_or_else(String::new, quote)).collect::<Vec<_>>().join(delimiter)
}

fn csv_field(v: &str) -> String {
    format!("\"{}\"", v.replace('"', "\"\""))
}

fn tsv_field(v: &str) -> String {
    if v.contains(['\t', '\n', '\r', '"']) { csv_field(v) } else { v.to_string() }
}

fn markdown_cell(v: &str) -> String {
    v.replace('\\', "\\\\").replace('|', "\\|").replace("\r\n", "<br>").replace(['\n', '\r'], "<br>")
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

/// `` `nome` `` com crases dobradas por dentro.
fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

pub fn qualified_table(db: &str, table: &str) -> String {
    format!("{}.{}", ident(db), ident(table))
}

/// Aceita `tabela` ou `banco.tabela`, com crases opcionais em cada identificador.
pub fn insert_target(input: &str) -> io::Result<String> {
    let parse = |token: &Token<'_>| match token.kind {
        TokenKind::Word if !token.text.starts_with('@') => Some(ident(token.text)),
        TokenKind::Id => token
            .text
            .strip_prefix('`')
            .and_then(|s| s.strip_suffix('`'))
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .map(|s| ident(&s.replace("``", "`"))),
        _ => None,
    };
    let target = match lex(input).as_slice() {
        [table] => parse(table),
        [db, dot, table] if dot.text == "." => parse(db).zip(parse(table)).map(|(db, table)| format!("{db}.{table}")),
        _ => None,
    };
    target.ok_or_else(|| {
        io::Error::other("Informe uma tabela no formato tabela ou banco.tabela. Use crases em nomes com espaços.")
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn como_a_v1() {
        let columns = ["id".to_string(), "nome".to_string()];
        let rows = [[Some("1"), Some("Ana \"A\"")], [Some("2"), None]];
        assert_eq!(csv(&columns, rows), "\u{feff}\"id\";\"nome\"\r\n\"1\";\"Ana \"\"A\"\"\"\r\n\"2\";");
    }

    fn sheet<'a>(columns: &'a [String], numeric: &'a [bool]) -> Sheet<'a> {
        Sheet { columns, numeric, table: "app.users", column: 0 }
    }

    fn render(format: Format, sheet: &Sheet, rows: &[Vec<Option<&str>>]) -> String {
        let mut writer = Writer::new(Vec::new(), format, sheet, None, true).unwrap();
        for row in rows {
            writer.row(row).unwrap();
        }
        String::from_utf8(writer.finish().unwrap()).unwrap()
    }

    fn cols() -> Vec<String> {
        vec!["id".into(), "nome".into()]
    }

    #[test]
    fn tsv_aspas_so_quando_precisa() {
        let c = cols();
        let rows = vec![vec![Some("1"), Some("Ana\tB")], vec![Some("2"), None]];
        let s = sheet(&c, &[true, false]);
        assert_eq!(render(Format::Tsv, &s, &rows), "id\tnome\n1\t\"Ana\tB\"\n2\t");
    }

    #[test]
    fn json_numeros_null_e_ordem_das_colunas() {
        let c = cols();
        let rows = vec![vec![Some("1"), Some("Ana \"A\"")], vec![Some("007"), None]];
        let s = sheet(&c, &[true, false]);
        assert_eq!(
            render(Format::Json, &s, &rows),
            "[\n  {\"id\": 1, \"nome\": \"Ana \\\"A\\\"\"},\n  {\"id\": \"007\", \"nome\": null}\n]"
        );
        assert_eq!(render(Format::Ndjson, &s, &rows).lines().count(), 2);
        assert_eq!(render(Format::Json, &sheet(&c, &[true, false]), &[]), "[]");
    }

    #[test]
    fn markdown_escapa_barra_e_quebra() {
        let c = cols();
        let rows = vec![vec![Some("1"), Some("a|b\nc")], vec![Some("2"), None]];
        let s = sheet(&c, &[true, false]);
        assert_eq!(
            render(Format::Markdown, &s, &rows),
            "| id | nome |\n| ---: | --- |\n| 1 | a\\|b<br>c |\n| 2 | NULL |"
        );
    }

    #[test]
    fn insert_em_lotes_e_literais_seguros() {
        let c = cols();
        let rows = vec![vec![Some("1"), Some("O'Neil")], vec![Some("x"), Some("c:\\tmp")], vec![None, None]];
        let s = sheet(&c, &[true, false]);
        assert_eq!(
            render(Format::Insert, &s, &rows),
            "INSERT INTO `app`.`users` (`id`, `nome`) VALUES\n  (1, 'O''Neil'),\n  ('x', CONVERT(X'633A5C746D70' USING utf8mb4)),\n  (NULL, NULL);"
        );
        let many: Vec<Vec<Option<&str>>> = (0..INSERT_BATCH + 1).map(|_| vec![Some("1"), None]).collect();
        assert_eq!(render(Format::Insert, &sheet(&c, &[true, false]), &many).matches("INSERT INTO").count(), 2);
    }

    #[test]
    fn lista_in_distinta_sem_null() {
        let c = cols();
        let rows =
            vec![vec![Some("1"), Some("a")], vec![Some("1"), None], vec![None, Some("b")], vec![Some("3"), Some("a")]];
        let mut s = sheet(&c, &[true, false]);
        assert_eq!(render(Format::InList, &s, &rows), "IN (1, 3)");
        s.column = 1;
        assert_eq!(render(Format::InList, &s, &rows), "IN ('a', 'b')");
    }
    #[test]
    fn update_uses_composite_key_without_changing_it() {
        let columns = ["tenant".into(), "id".into(), "note".into()];
        let sheet = sheet(&columns, &[false, true, false]);
        let update = UpdateSpec { db: "base".into(), table: "with.dot".into(), keys: vec![0, 1], columns: vec![2] };
        let mut writer = Writer::new(Vec::new(), Format::Update, &sheet, Some(&update), false).unwrap();
        writer.row(&[Some("a'b"), Some("31"), None]).unwrap();
        assert!(writer.row(&[Some("a"), None, Some("y")]).is_err());
        let sql = String::from_utf8(writer.finish().unwrap()).unwrap();
        assert_eq!(sql, "UPDATE `base`.`with.dot` SET `note` = NULL WHERE `tenant` = 'a''b' AND `id` = 31;");
        assert_eq!(insert_target("`x.y`.`mine``one`").unwrap(), "`x.y`.`mine``one`");
    }
}
