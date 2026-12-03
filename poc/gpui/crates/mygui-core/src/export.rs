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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn como_a_v1() {
        let columns = ["id".to_string(), "nome".to_string()];
        let rows = [[Some("1"), Some("Ana \"A\"")], [Some("2"), None]];
        assert_eq!(csv(&columns, rows), "\u{feff}\"id\";\"nome\"\r\n\"1\";\"Ana \"\"A\"\"\"\r\n\"2\";");
    }
}
