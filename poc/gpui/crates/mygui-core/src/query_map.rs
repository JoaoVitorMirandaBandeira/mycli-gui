//! Leitura estrutural do SELECT pelo mesmo parser usado no editor.
use std::ops::Range;
use tree_sitter::{Node, Parser};

pub struct QueryMap {
    pub scopes: Vec<Scope>,
    pub partial: bool,
}

pub struct Scope {
    pub name: String,
    pub span: Range<usize>,
    pub sources: Vec<Source>,
    pub filters: Vec<Filter>,
    pub columns: Vec<Column>,
    pub hints: Vec<String>,
}

pub struct Source {
    pub name: String,
    pub alias: String,
    pub span: Range<usize>,
    pub upstream: Option<usize>,
    pub join: Option<String>,
    pub condition: Option<String>,
    pub condition_span: Option<Range<usize>>,
    db: Option<String>,
    base: String,
    explicit_alias: bool,
}

pub struct Column {
    pub name: String,
    pub span: Range<usize>,
    pub origins: Vec<String>,
    pub unresolved: bool,
}

pub struct Filter {
    pub text: String,
    pub span: Range<usize>,
    pub sources: Vec<String>,
}

pub type CachedColumn<'a> = &'a dyn Fn(Option<&str>, &str, &str) -> Option<bool>;

fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..node.named_child_count()).filter_map(move |i| node.named_child(i as u32))
}

fn child<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    children(node).find(|n| n.kind() == kind)
}

fn identifier(sql: &str, node: Node<'_>) -> String {
    let text = &sql[node.byte_range()];
    text.strip_prefix('`').and_then(|s| s.strip_suffix('`')).map_or_else(|| text.to_owned(), |s| s.replace("``", "`"))
}

pub fn analyze(sql: &str, cached_column: CachedColumn<'_>) -> Option<QueryMap> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_sequel::LANGUAGE.into()).ok()?;
    let tree = parser.parse(sql, None)?;
    let root = tree.root_node();
    let mut statements = children(root).filter(|n| n.kind() == "statement");
    let statement = statements.next()?;
    if statements.next().is_some() || child(statement, "select").is_none() {
        return None;
    }
    let mut map = QueryMap { scopes: Vec::new(), partial: root.has_error() };
    scope(&mut map, sql, statement, "Consulta".into(), &[], cached_column);
    Some(map)
}

fn scope(
    map: &mut QueryMap,
    sql: &str,
    node: Node<'_>,
    name: String,
    inherited: &[(String, usize)],
    cache: CachedColumn<'_>,
) -> usize {
    let mut ctes = inherited.to_vec();
    for cte in children(node).filter(|n| n.kind() == "cte") {
        if let (Some(label), Some(body)) = (child(cte, "identifier"), child(cte, "statement")) {
            let label = identifier(sql, label);
            let id = scope(map, sql, body, format!("CTE {label}"), &ctes, cache);
            let mut cursor = cte.walk();
            for (column, argument) in
                map.scopes[id].columns.iter_mut().zip(cte.children_by_field_name("argument", &mut cursor))
            {
                column.name = identifier(sql, argument);
            }
            ctes.push((label, id));
        }
    }
    let mut local =
        Scope { name, span: node.byte_range(), sources: vec![], filters: vec![], columns: vec![], hints: vec![] };
    if let Some(from) = child(node, "from") {
        for part in children(from) {
            match part.kind() {
                "relation" => add_source(map, &mut local, sql, part, None, &ctes, cache),
                "join" | "cross_join" | "lateral_join" | "lateral_cross_join" => {
                    if let Some(relation) = child(part, "relation") {
                        add_source(map, &mut local, sql, relation, Some(part), &ctes, cache);
                    }
                }
                _ => {}
            }
        }
        let grouped = child(from, "group_by").and_then(|group| child(group, "having"));
        for filter in children(from).filter(|n| matches!(n.kind(), "where" | "having")).chain(grouped) {
            let mut refs = Vec::new();
            fields(filter, &mut refs);
            let mut sources = vec![];
            for field in refs {
                if let Some((source, _)) = resolve(map, sql, &local.sources, field, cache)
                    && !sources.contains(&source.alias)
                {
                    sources.push(source.alias.clone());
                }
            }
            if filter.kind() == "where"
                && let Some(predicate) = filter.child_by_field_name("predicate")
            {
                let mut rejected = vec![];
                null_rejecting_fields(sql, predicate, &mut rejected);
                for source in local
                    .sources
                    .iter()
                    .filter(|source| source.join.as_deref().is_some_and(|kind| kind.starts_with("LEFT")))
                {
                    if rejected.iter().any(|&field| {
                        resolve(map, sql, &local.sources, field, cache)
                            .is_some_and(|(resolved, _)| resolved.span == source.span)
                    }) {
                        local.hints.push(format!(
                            "WHERE elimina as linhas sem correspondência do LEFT JOIN em {}",
                            source.alias
                        ));
                    }
                }
            }
            local.filters.push(Filter {
                text: sql[filter.byte_range()].to_owned(),
                span: filter.byte_range(),
                sources,
            });
        }
    }

    if let Some(expr) = child(node, "select").and_then(|select| child(select, "select_expression")) {
        for term in children(expr).filter(|n| n.kind() == "term") {
            let Some(value) = term.child_by_field_name("value") else { continue };
            let name = term
                .child_by_field_name("alias")
                .map(|n| identifier(sql, n))
                .or_else(|| (value.kind() == "field").then(|| field_name(sql, value)).flatten())
                .unwrap_or_else(|| sql[value.byte_range()].to_owned());
            let mut origins = vec![];
            let mut nested = vec![];
            subqueries(value, &mut nested);
            let mut unresolved = value.kind() == "all_fields" || !nested.is_empty() || value.kind() == "subquery";
            let mut refs = vec![];
            fields(value, &mut refs);
            if value.kind() == "all_fields" && local.sources.len() > 1 {
                local.hints.push("SELECT * em consulta com várias fontes".into());
            }
            for field in refs {
                if let Some((source, column)) = resolve(map, sql, &local.sources, field, cache) {
                    if let Some(id) = source.upstream {
                        let entry = map.scopes[id].columns.iter().find(|c| c.name.eq_ignore_ascii_case(&column));
                        if let Some(entry) = entry {
                            unresolved |= entry.unresolved;
                            for origin in &entry.origins {
                                if !origins.contains(origin) {
                                    origins.push(origin.clone());
                                }
                            }
                        } else {
                            unresolved = true;
                        }
                    } else {
                        let origin = format!("{}.{column}", source.name);
                        if !origins.contains(&origin) {
                            origins.push(origin);
                        }
                    }
                } else {
                    unresolved = true;
                    if let Some(column) = ambiguous_field(map, sql, &local.sources, field, cache) {
                        let hint = format!("Coluna ambígua: {column}");
                        if !local.hints.contains(&hint) {
                            local.hints.push(hint);
                        }
                    }
                }
            }
            local.columns.push(Column { name, span: term.byte_range(), origins, unresolved });
        }
    }

    let mut nested = vec![];
    subqueries(node, &mut nested);
    for query in nested {
        if local.sources.iter().any(|s| s.span.start <= query.start_byte() && s.span.end >= query.end_byte()) {
            continue;
        }
        if child(query, "select").is_some() {
            let label = format!("Subconsulta {}", query.start_byte() + 1);
            scope(map, sql, query, label, &ctes, cache);
        }
    }
    warn_unused_aliases(sql, node, &mut local);
    let id = map.scopes.len();
    map.scopes.push(local);
    id
}

fn add_source(
    map: &mut QueryMap,
    scope_: &mut Scope,
    sql: &str,
    relation: Node<'_>,
    join: Option<Node<'_>>,
    ctes: &[(String, usize)],
    cache: CachedColumn<'_>,
) {
    let alias = relation.child_by_field_name("alias").map(|n| identifier(sql, n));
    let (name, base, db, upstream) = if let Some(object) = child(relation, "object_reference") {
        let base = object.child_by_field_name("name").map_or_else(|| identifier(sql, object), |n| identifier(sql, n));
        let db = object.child_by_field_name("schema").map(|n| identifier(sql, n));
        let upstream = db
            .is_none()
            .then(|| ctes.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(&base)).map(|(_, id)| *id))
            .flatten();
        (sql[object.byte_range()].to_owned(), base, db, upstream)
    } else if let Some(query) = child(relation, "subquery") {
        let base = alias.clone().unwrap_or_else(|| "Derivada".into());
        let upstream = scope(map, sql, query, format!("Derivada {base}"), ctes, cache);
        (base.clone(), base, None, Some(upstream))
    } else {
        return;
    };
    let kind = join
        .map(|n| {
            let words: Vec<_> = children(n)
                .filter(|c| {
                    matches!(
                        c.kind(),
                        "keyword_left"
                            | "keyword_right"
                            | "keyword_full"
                            | "keyword_inner"
                            | "keyword_outer"
                            | "keyword_natural"
                            | "keyword_cross"
                    )
                })
                .map(|c| sql[c.byte_range()].to_uppercase())
                .collect();
            if words.is_empty() {
                if n.kind().contains("cross") { "CROSS JOIN".into() } else { "JOIN".into() }
            } else {
                format!("{} JOIN", words.join(" "))
            }
        })
        .or_else(|| (!scope_.sources.is_empty()).then(|| "CROSS JOIN".into()));
    let condition = join.and_then(|n| n.child_by_field_name("predicate").or_else(|| child(n, "list")));
    if kind.as_ref().is_some_and(|k| !k.starts_with("NATURAL")) && condition.is_none() {
        scope_.hints.push(format!("{} sem condição em {name}", kind.as_deref().unwrap_or("JOIN")));
    }
    scope_.sources.push(Source {
        name,
        explicit_alias: alias.is_some(),
        alias: alias.unwrap_or_else(|| base.clone()),
        span: relation.byte_range(),
        upstream,
        join: kind,
        condition: condition.map(|n| sql[n.byte_range()].to_owned()),
        condition_span: condition.map(|n| n.byte_range()),
        db,
        base,
    });
}

// Comparações diretas sob AND rejeitam NULL. Não atravessa OR, COALESCE ou NOT.
fn null_rejecting_fields<'a>(sql: &str, node: Node<'a>, out: &mut Vec<Node<'a>>) {
    if node.kind() == "parenthesized_expression" {
        if let Some(inner) = children(node).next() {
            null_rejecting_fields(sql, inner, out);
        }
        return;
    }
    let Some(operator) = node.child_by_field_name("operator") else { return };
    let operator = sql[operator.byte_range()].to_ascii_uppercase();
    for operand in ["left", "right"].iter().filter_map(|field| node.child_by_field_name(field)) {
        if operator == "AND" {
            null_rejecting_fields(sql, operand, out);
        } else if matches!(operator.as_str(), "=" | "!=" | "<>" | "<" | ">" | "<=" | ">=" | "LIKE")
            && operand.kind() == "field"
        {
            out.push(operand);
        }
    }
}

fn fields<'a>(node: Node<'a>, out: &mut Vec<Node<'a>>) {
    match node.kind() {
        "field" => out.push(node),
        "subquery" | "statement" => {}
        _ => children(node).for_each(|c| fields(c, out)),
    }
}

fn subqueries<'a>(node: Node<'a>, out: &mut Vec<Node<'a>>) {
    for node in children(node) {
        match node.kind() {
            "subquery" => out.push(node),
            "cte" => {}
            _ => subqueries(node, out),
        }
    }
}

fn field_name(sql: &str, field: Node<'_>) -> Option<String> {
    field.child_by_field_name("column").or_else(|| child(field, "identifier")).map(|n| identifier(sql, n))
}

fn has_column(map: &QueryMap, source: &Source, column: &str, cache: CachedColumn<'_>) -> Option<bool> {
    if let Some(id) = source.upstream {
        let columns = &map.scopes[id].columns;
        if columns.iter().any(|c| c.name.eq_ignore_ascii_case(column)) {
            Some(true)
        } else if columns.iter().any(|c| c.unresolved) {
            None
        } else {
            Some(false)
        }
    } else {
        cache(source.db.as_deref(), &source.base, column)
    }
}

fn ambiguous_field(
    map: &QueryMap,
    sql: &str,
    sources: &[Source],
    field: Node<'_>,
    cache: CachedColumn<'_>,
) -> Option<String> {
    if child(field, "object_reference").is_some() {
        return None;
    }
    let column = field_name(sql, field)?;
    (sources.iter().filter(|s| has_column(map, s, &column, cache) == Some(true)).take(2).count() == 2).then_some(column)
}

fn warn_unused_aliases(sql: &str, node: Node<'_>, scope: &mut Scope) {
    // Nem um alias de tabela derivada, nem usos em subconsultas correlacionadas
    // ou construções dependentes de qualificador podem ser julgados só pelo escopo.
    fn seen(sql: &str, node: Node<'_>, alias: &str) -> bool {
        if node.kind() == "object_reference" {
            return node.child_by_field_name("name").is_some_and(|n| identifier(sql, n).eq_ignore_ascii_case(alias));
        }
        if node.kind() == "relation" {
            return children(node).any(|n| n.kind() == "subquery" && seen(sql, n, alias));
        }
        children(node).any(|n| seen(sql, n, alias))
    }

    for source in scope.sources.iter().filter(|s| s.explicit_alias && s.upstream.is_none()) {
        if !seen(sql, node, &source.alias) {
            scope.hints.push(format!("Alias {} sem referência no SQL", source.alias));
        }
    }
}

fn resolve<'a>(
    map: &QueryMap,
    sql: &str,
    sources: &'a [Source],
    field: Node<'_>,
    cache: CachedColumn<'_>,
) -> Option<(&'a Source, String)> {
    let column = field_name(sql, field)?;
    if let Some(object) = child(field, "object_reference") {
        let label = identifier(sql, object.child_by_field_name("name").unwrap_or(object));
        let mut matches = sources.iter().filter(|s| s.alias.eq_ignore_ascii_case(&label));
        let source = matches.next()?;
        return matches.next().is_none().then_some((source, column));
    }
    let mut candidates = sources.iter().filter(|s| has_column(map, s, &column, cache) != Some(false));
    let source = candidates.next()?;
    candidates.next().is_none().then_some((source, column))
}

#[cfg(test)]
mod tests {
    #[test]
    fn resolves_lineage_across_ctes_and_marks_filters() {
        let sql = "WITH totals AS (SELECT p.amount * p.rate AS total FROM payments p) SELECT t.total AS revenue FROM totals t LEFT JOIN clients c ON c.id = t.total WHERE c.id > 0";
        let map = super::analyze(sql, &|_, _, _| None).unwrap();
        let top = map.scopes.last().unwrap();
        assert_eq!(top.sources.len(), 2);
        assert_eq!(top.sources[1].join.as_deref(), Some("LEFT JOIN"));
        assert_eq!(top.columns[0].origins, ["payments.amount", "payments.rate"]);
        assert_eq!(top.filters[0].sources, ["c"]);
        assert!(top.hints.iter().any(|h| h.contains("LEFT JOIN")));
    }

    #[test]
    fn resolves_unqualified_fields_only_with_enough_cached_metadata() {
        let sql = "SELECT email FROM users u LEFT JOIN teams t ON t.id = u.team_id WHERE t.id > 0 OR t.id IS NULL";
        let without_cache = super::analyze(sql, &|_, _, _| None).unwrap();
        assert!(without_cache.scopes[0].columns[0].unresolved);
        assert!(!without_cache.scopes[0].hints.iter().any(|hint| hint.contains("LEFT JOIN")));
        let with_cache = super::analyze(sql, &|_, table, column| Some(table == "users" && column == "email")).unwrap();
        assert_eq!(with_cache.scopes[0].columns[0].origins, ["users.email"]);
        assert!(!with_cache.scopes[0].columns[0].unresolved);
    }
    #[test]
    fn walks_derived_column_names_and_reports_ambiguous_fields() {
        let map = super::analyze("SELECT d.amount FROM (SELECT p.amount FROM payments p) d", &|_, _, _| None).unwrap();
        assert_eq!(map.scopes.last().unwrap().columns[0].origins, ["payments.amount"]);
        let map = super::analyze("SELECT id FROM a JOIN b AS other ON a.id > 0", &|_, _, _| Some(true)).unwrap();
        let scope = &map.scopes[0];
        assert!(scope.hints.iter().any(|hint| hint.contains("ambígua")));
        assert!(scope.hints.iter().any(|hint| hint.contains("other")));
    }
}
