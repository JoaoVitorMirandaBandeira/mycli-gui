//! Comparação de schemas (#37, parte 1): modelo de um banco, diferença entre dois bancos e o
//! script `ALTER` que deixa o destino igual à origem. Só regras puras, sem banco nem interface:
//! o script é texto para o usuário revisar, nunca é executado aqui.
mod diff;
mod model;
mod normalize;
mod script;

pub use diff::{Atributo, Delta, Destrutivel, Diferencas, MudancaTabela, diff, estreita};
pub use model::{
    Banco, ChaveEstrangeira, Codigo, Coluna, ColunaGerada, ColunaIndice, Indice, Padrao, Tabela, TipoCodigo,
};
pub use script::script;

// Peças que o editor de tabela (`table_edit`) reaproveita para comparar e gerar SQL.
pub(crate) use diff::{colunas_movidas, mudanca_chave, mudanca_coluna, mudanca_indice, troca_charset};
#[cfg(test)]
pub(crate) use model::testes;
pub(crate) use normalize::{chave_charset, chave_nome};
pub(crate) use script::{definicao_chave, definicao_coluna, definicao_indice, drop_indice, texto_sql};
