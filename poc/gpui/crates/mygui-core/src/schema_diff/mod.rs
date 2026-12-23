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
