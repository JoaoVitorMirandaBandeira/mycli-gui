//! A árvore do plano: blocos, operações, nested loops e tabelas.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Block,
    Op,
    Nl,
    Table,
    Msg,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Block => "block",
            Kind::Op => "op",
            Kind::Nl => "nl",
            Kind::Table => "table",
            Kind::Msg => "msg",
        }
    }

    /// Largura e altura da caixa no diagrama.
    pub fn size(self) -> (f64, f64) {
        match self {
            Kind::Table => (196.0, 88.0),
            Kind::Op => (160.0, 48.0),
            Kind::Block => (196.0, 46.0),
            Kind::Msg => (196.0, 40.0),
            Kind::Nl => (40.0, 40.0),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Est {
    pub rows: Option<f64>,
    pub scan: Option<f64>,
    pub filtered: Option<f64>,
    pub cost: Option<f64>,
    pub read: Option<f64>,
    pub eval: Option<f64>,
    pub prefix: Option<f64>,
    pub data: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub kind: Kind,
    pub title: Option<String>,
    pub access: Option<String>,
    pub key: Option<String>,
    pub cond: Option<String>,
    pub detail: Option<String>,
    pub flags: Vec<String>,
    pub est: Est,
    pub raw: Value,
    pub buffer: Option<String>,
    pub frame: Option<String>,
    pub sub: bool,
    pub dependent: bool,
    pub derived: bool,
    pub children: Vec<Node>,
    pub joins: Vec<String>,
    pub mult: f64,
    pub share: f64,
    pub pct: f64,
    /// Posição no diagrama: (x do centro, y do topo, largura, altura).
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Losangos de um nested loop: o centro de cada um.
    pub diamonds: Vec<(f64, f64)>,
    pub(super) lw: f64,
    pub(super) lh: f64,
    pub(super) ax: f64,
    pub(super) cx: Vec<f64>,
}

impl Node {
    pub(super) fn new(kind: Kind, title: Option<String>, raw: Value) -> Self {
        Node {
            kind,
            title,
            raw,
            access: None,
            key: None,
            cond: None,
            detail: None,
            flags: vec![],
            est: Est::default(),
            buffer: None,
            frame: None,
            sub: false,
            dependent: false,
            derived: false,
            children: vec![],
            joins: vec![],
            mult: 1.0,
            share: 0.0,
            pct: 0.0,
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            diamonds: vec![],
            lw: 0.0,
            lh: 0.0,
            ax: 0.0,
            cx: vec![],
        }
    }

    /// Visita em pré-ordem.
    pub fn walk<'a>(&'a self, out: &mut Vec<(&'a Node, usize)>, depth: usize) {
        out.push((self, depth));
        for c in &self.children {
            c.walk(out, depth + 1);
        }
    }

    /// Cor do tipo de acesso, como no MySQL Workbench.
    pub fn access_color(&self) -> &'static str {
        access_color(self.access.as_deref())
    }

    /// Caixas ocupadas no diagrama (esquerda, topo, direita, base).
    pub fn boxes(&self) -> Vec<[f64; 4]> {
        if self.kind == Kind::Nl {
            self.diamonds.iter().map(|&(x, y)| [x - 20.0, y - 20.0, x + 20.0, y + 20.0]).collect()
        } else {
            vec![[self.x - self.w / 2.0, self.y, self.x + self.w / 2.0, self.y + self.h]]
        }
    }
}

/// Nome e explicação de cada `access_type`, como no MySQL Workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub color: &'static str,
    pub en: &'static str,
    pub pt: &'static str,
    pub hint: &'static str,
}

/// Todos os tipos de acesso que a v1 conhece; qualquer outro é cinza e sem texto.
pub const ACCESS: &[(&str, Access)] = &[
    (
        "system",
        Access {
            color: "blue",
            en: "Single Row (system constant)",
            pt: "Linha única (system)",
            hint: "Custo muito baixo: tabela com uma linha só.",
        },
    ),
    (
        "const",
        Access {
            color: "blue",
            en: "Single Row (constant)",
            pt: "Linha única (constante)",
            hint: "Custo muito baixo: lida uma vez, no início.",
        },
    ),
    (
        "eq_ref",
        Access {
            color: "green",
            en: "Unique Key Lookup",
            pt: "Busca por chave única",
            hint: "Custo baixo: no máximo uma linha para cada linha da tabela anterior.",
        },
    ),
    (
        "ref",
        Access {
            color: "green",
            en: "Non-Unique Key Lookup",
            pt: "Busca por chave não única",
            hint: "Baixo a médio: depende de quantas linhas casam com a chave.",
        },
    ),
    (
        "ref_or_null",
        Access {
            color: "green",
            en: "Key Lookup + Fetch NULL Values",
            pt: "Busca por chave + NULL",
            hint: "Baixo a médio: como a busca por chave, mais uma busca pelos NULL.",
        },
    ),
    (
        "fulltext",
        Access {
            color: "yellow",
            en: "Fulltext Index Search",
            pt: "Busca full-text",
            hint: "Especializado: usa o índice FULLTEXT.",
        },
    ),
    (
        "index_merge",
        Access {
            color: "green",
            en: "Index Merge",
            pt: "Combinação de índices",
            hint: "Médio: une o resultado de vários índices; um índice composto pode ser melhor.",
        },
    ),
    (
        "unique_subquery",
        Access {
            color: "orange",
            en: "Unique Key Lookup into table of subquery",
            pt: "Chave única na subquery",
            hint: "Baixo: o IN (subquery) vira busca por chave primária.",
        },
    ),
    (
        "index_subquery",
        Access {
            color: "orange",
            en: "Non-Unique Key Lookup into table of subquery",
            pt: "Chave não única na subquery",
            hint: "Baixo a médio: o IN (subquery) vira busca por índice.",
        },
    ),
    (
        "range",
        Access {
            color: "orange",
            en: "Index Range Scan",
            pt: "Faixa de índice",
            hint: "Médio: lê só um intervalo do índice.",
        },
    ),
    (
        "index",
        Access {
            color: "red",
            en: "Full Index Scan",
            pt: "Varredura completa de índice",
            hint: "Alto: percorre o índice inteiro (melhor que ALL quando é de cobertura).",
        },
    ),
    (
        "ALL",
        Access {
            color: "red",
            en: "Full Table Scan",
            pt: "Varredura completa da tabela",
            hint: "Muito alto em tabelas grandes: lê todas as linhas.",
        },
    ),
];

pub fn access(kind: &str) -> Option<&'static Access> {
    ACCESS.iter().find(|(k, _)| *k == kind).map(|(_, a)| a)
}

pub fn access_color(kind: Option<&str>) -> &'static str {
    kind.and_then(access).map_or("gray", |a| a.color)
}

/// Cor no modo "% do custo".
pub fn heat(pct: f64) -> &'static str {
    if pct >= 0.4 {
        "red"
    } else if pct >= 0.2 {
        "orange"
    } else if pct >= 0.07 {
        "yellow"
    } else {
        "green"
    }
}

pub struct Plan {
    pub root: Node,
    pub total: f64,
    pub width: f64,
    pub height: f64,
}

impl Plan {
    pub fn nodes(&self) -> Vec<(&Node, usize)> {
        let mut out = vec![];
        self.root.walk(&mut out, 0);
        out
    }
}
