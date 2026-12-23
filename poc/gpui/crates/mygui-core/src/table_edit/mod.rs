//! Editor de tabela (#35, parte 3): rascunho com identidade, validação, o `ALTER` ou `CREATE` que o
//! usuário revisa antes de rodar, e o algoritmo que o servidor usa em cada mudança. Só regras puras:
//! não lê o banco, não executa SQL e não tem interface. O modelo de tabela é o de `schema_diff`.
mod algoritmo;
mod alterar;
mod padrao;
mod rascunho;
mod sobras;
mod validar;

pub use algoritmo::{Algoritmo, Nivel, Servidor, Versao, algoritmo};
pub use alterar::{Alteracao, Mudanca, Nulidade, Operacao, Prefixo, Tipo, alterar, criar};
pub use padrao::{Escolha, EscolhaError};
pub use rascunho::{
    Alvo, ChaveRascunho, ColunaIndiceRascunho, ColunaRascunho, IndiceRascunho, Rascunho, TextosChave,
    com_auto_increment,
};
pub use sobras::{Item, Sobra, perdas, sobras as sobras_do_show_create};
pub use validar::{CAMPO_PADRAO, Onde, Problema, validar};

/// Motivo de recusa do rascunho ao gerar SQL.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EdicaoError {
    #[error("o rascunho tem problemas de validação; corrija-os antes de gerar o SQL")]
    Invalido(Vec<Problema>),
    #[error("`{0}` não existe na tabela original")]
    OrigemDesconhecida(String),
}
