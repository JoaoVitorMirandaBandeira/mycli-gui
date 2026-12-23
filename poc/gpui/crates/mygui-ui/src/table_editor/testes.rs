//! Fixtures sintéticas da tela de tabela. Os auxiliares de `mygui_core::schema_diff` são só do
//! próprio crate, então a interface monta os seus.
use mygui_core::schema_diff::{Coluna, ColunaIndice, Indice, Tabela};

pub fn coluna(nome: &str, tipo: &str) -> Coluna {
    Coluna {
        nome: nome.into(),
        tipo: tipo.into(),
        nulo: true,
        padrao: None,
        extra: String::new(),
        comentario: String::new(),
        collation: None,
        gerada: None,
    }
}

pub fn tabela(nome: &str, colunas: Vec<Coluna>) -> Tabela {
    Tabela {
        nome: nome.into(),
        engine: "InnoDB".into(),
        charset: "utf8mb4".into(),
        collation: "utf8mb4_0900_ai_ci".into(),
        comentario: String::new(),
        colunas,
        indices: Vec::new(),
        indices_nao_comparados: Vec::new(),
        chaves_estrangeiras: Vec::new(),
    }
}

pub fn indice(nome: &str, unico: bool, colunas: &[&str]) -> Indice {
    Indice {
        nome: nome.into(),
        unico,
        tipo: "BTREE".into(),
        colunas: colunas.iter().map(|c| ColunaIndice { nome: (*c).into(), prefixo: None, desc: false }).collect(),
    }
}
