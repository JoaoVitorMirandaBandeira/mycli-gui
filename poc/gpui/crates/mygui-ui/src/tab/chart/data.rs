use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, NaiveDateTime};
use mygui_db::{ResultSet, Row};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Bars,
    Line,
    Pie,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bars => "Barras",
            Self::Line => "Linha",
            Self::Pie => "Pizza",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Aggregate {
    Sum,
    Count,
    Average,
}

impl Aggregate {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sum => "Soma",
            Self::Count => "Contagem",
            Self::Average => "Média",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Column {
    index: usize,
    name: String,
}

impl Column {
    pub fn new(index: usize, set: &ResultSet) -> Self {
        Self { index, name: set.columns[index].clone() }
    }

    pub fn label(&self, set: &ResultSet) -> String {
        if set.columns.iter().filter(|name| **name == self.name).count() > 1 {
            format!("{} ({})", self.name, self.index + 1)
        } else {
            self.name.clone()
        }
    }

    pub fn is_numeric(&self, set: &ResultSet) -> bool {
        numeric(set, self.index)
    }

    fn resolve(&mut self, set: &ResultSet) -> bool {
        if set.columns.get(self.index) == Some(&self.name) {
            return true;
        }
        let mut matches = set.columns.iter().enumerate().filter(|(_, name)| **name == self.name);
        if let Some((index, _)) = matches.next()
            && matches.next().is_none()
        {
            self.index = index;
            return true;
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Config {
    pub kind: Kind,
    pub x: Column,
    pub y: Option<Column>,
    pub aggregate: Aggregate,
}

impl Config {
    // Usa os metadados do protocolo; as datas ISO vindas de DATE_FORMAT também podem orientar a sugestão.
    pub fn suggest(set: &ResultSet, sample: &[Row]) -> Self {
        let temporal = (0..set.columns.len()).find(|&i| date_column(set, sample, i));
        let x = temporal.or_else(|| (0..set.columns.len()).find(|&i| !numeric(set, i))).unwrap_or(0);
        let y = (0..set.columns.len()).find(|&i| i != x && numeric(set, i)).map(|i| Column::new(i, set));
        Self {
            kind: if temporal.is_some() { Kind::Line } else { Kind::Bars },
            x: Column::new(x, set),
            aggregate: if y.is_some() { Aggregate::Sum } else { Aggregate::Count },
            y,
        }
    }

    pub fn resolve(mut self, set: &ResultSet) -> Option<Self> {
        (self.x.resolve(set) && self.y.as_mut().is_none_or(|y| y.resolve(set))).then_some(self)
    }

    pub fn y_label(&self, set: &ResultSet) -> String {
        match &self.y {
            Some(y) => format!("{} de {}", self.aggregate.label(), y.label(set)),
            None => "Contagem de linhas".into(),
        }
    }
}

#[derive(Debug)]
pub(super) struct Point {
    pub label: String,
    pub value: f64,
    pub time: Option<f64>,
}

pub(super) const SAMPLE_ROWS: usize = 128;
const MAX_GROUPS: usize = 1_000;

pub(super) fn numeric(set: &ResultSet, index: usize) -> bool {
    set.numeric.get(index) == Some(&true)
}

pub(super) fn cell(row: &Row, index: usize) -> Option<&str> {
    row.get(index)?.as_deref()
}

fn number(value: &str) -> Option<f64> {
    value.trim().parse::<f64>().ok().filter(|value| value.is_finite())
}

fn timestamp(value: &str) -> Option<f64> {
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .or_else(|| NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f").ok())
        .or_else(|| NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f").ok());
    let time = date.map(|d| d.and_utc()).or_else(|| DateTime::parse_from_rfc3339(value).ok().map(|d| d.to_utc()))?;
    Some(time.timestamp() as f64 + f64::from(time.timestamp_subsec_micros()) / 1_000_000.)
}

fn date_column(set: &ResultSet, sample: &[Row], index: usize) -> bool {
    if set.temporal.get(index) == Some(&true) {
        return true;
    }
    let values = || sample.iter().filter_map(move |row| cell(row, index));
    values().next().is_some() && values().all(|value| timestamp(value).is_some())
}

#[derive(Default)]
struct Group {
    count: usize,
    sum: f64,
    mean: f64,
}

pub(super) fn points<R: std::borrow::Borrow<Row>>(
    config: &Config,
    rows: impl IntoIterator<Item = Result<R, String>>,
) -> Result<Vec<Point>, String> {
    let mut groups = BTreeMap::<Option<String>, Group>::new();
    for row in rows {
        let row = row?;
        let row = row.borrow();
        let y = config.y.as_ref().and_then(|col| cell(row, col.index));
        let value = match config.aggregate {
            Aggregate::Count => f64::from(config.y.is_none() || y.is_some()),
            _ => match y.and_then(number) {
                Some(value) => value,
                None => continue,
            },
        };
        let label = cell(row, config.x.index);
        if label.is_some_and(|label| label.len() > 4_096) {
            return Err("O eixo horizontal contém valores longos demais. Escolha outra coluna.".into());
        }
        let group = groups.entry(label.map(str::to_owned)).or_default();
        match config.aggregate {
            Aggregate::Sum => group.sum += value,
            Aggregate::Average => {
                group.count += 1;
                let ratio = 1. / group.count as f64;
                group.mean = group.mean * (1. - ratio) + value * ratio;
            }
            Aggregate::Count => group.count += value as usize,
        }
        if groups.len() > MAX_GROUPS {
            return Err(format!("Mais de {MAX_GROUPS} grupos. Reduza as categorias com um filtro no SQL."));
        }
    }
    let mut points = Vec::with_capacity(groups.len());
    for (label, group) in groups {
        let value = match config.aggregate {
            Aggregate::Count => group.count as f64,
            Aggregate::Sum => group.sum,
            Aggregate::Average => group.mean,
        };
        if !value.is_finite() {
            return Err("O valor agregado excede a escala do gráfico.".into());
        }
        let time = label.as_deref().and_then(timestamp);
        points.push(Point { label: label.unwrap_or_else(|| "(NULL)".into()), value, time });
    }
    if points.is_empty() {
        return Err("O resultado não contém valores para esta configuração.".into());
    }
    if points.iter().all(|point| point.time.is_some()) {
        points.sort_by(|a, b| a.time.unwrap_or_default().total_cmp(&b.time.unwrap_or_default()));
    }
    if config.kind == Kind::Pie {
        if points.len() > 12 {
            return Err("A pizza aceita até 12 categorias. Escolha barras ou linhas para ver todas.".into());
        }
        if points.iter().any(|p| p.value < 0.) || points.iter().all(|p| p.value == 0.) {
            return Err("A pizza requer valores não negativos e pelo menos um valor positivo.".into());
        }
    }
    Ok(points)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in super::super) fn result(rows: &[(Option<&str>, Option<&str>)]) -> ResultSet {
        ResultSet {
            columns: vec!["grupo".into(), "valor".into()],
            numeric: vec![false, true],
            rows: rows.iter().map(|&(x, y)| Box::new([x.map(Into::into), y.map(Into::into)]) as Row).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn suggests_line_for_dates_and_bars_for_categories() {
        let set = result(&[(Some("2026-12-10"), Some("9")), (Some("2026-12-01"), Some("5"))]);
        let config = Config::suggest(&set, &set.rows);
        assert_eq!(config.kind, Kind::Line);
        let points = points(&config, set.rows.iter().map(Ok)).unwrap();
        assert_eq!(points[0].label, "2026-12-01");
        assert_eq!(points[1].time.unwrap() - points[0].time.unwrap(), 9. * 86_400.);

        let set = result(&[(Some("A"), Some("2")), (Some("B"), Some("3"))]);
        assert_eq!(Config::suggest(&set, &set.rows).kind, Kind::Bars);
    }

    #[test]
    fn aggregates_nulls_and_signed_numbers() {
        let set = result(&[
            (Some("A"), Some("-1.5")),
            (Some("A"), Some("4.5")),
            (Some("A"), None),
            (Some("B"), Some("NaN")),
            (None, Some("2")),
        ]);
        let mut config = Config::suggest(&set, &set.rows);
        let values = |config: &Config| {
            points(config, set.rows.iter().map(Ok)).unwrap().iter().map(|p| p.value).collect::<Vec<_>>()
        };
        assert_eq!(values(&config), [2., 3.]);
        config.aggregate = Aggregate::Average;
        assert_eq!(values(&config), [2., 1.5]);
        config.aggregate = Aggregate::Count;
        assert_eq!(values(&config), [1., 2., 1.]);
        config.y = None;
        assert_eq!(values(&config), [1., 3., 1.]);
    }

    #[test]
    fn pie_rejects_negative_groups_and_resolves_reordered_columns() {
        let set = result(&[(Some("A"), Some("5")), (Some("B"), Some("-4"))]);
        let mut config = Config::suggest(&set, &set.rows);
        config.kind = Kind::Pie;
        assert!(points(&config, set.rows.iter().map(Ok)).is_err());
        let mut reordered = set.clone();
        reordered.columns.swap(0, 1);
        assert_eq!(config.resolve(&reordered).unwrap().x.index, 1);
    }
}
