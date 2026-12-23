//! Padrão de uma coluna como o editor o oferece: nenhum, NULL, texto ou expressão. O modelo guarda
//! só `Option<Padrao>`, em que `None` é "sem padrão"; o NULL explícito é o mesmo `None` numa coluna
//! que aceita NULL (o servidor põe `DEFAULT NULL` implícito). Por isso a escolha é lida da coluna
//! e nunca guardada à parte: o que o editor mostra é o que o SQL vai dizer.
use thiserror::Error;

use crate::schema_diff::{Coluna, Padrao};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Escolha {
    Nenhum,
    Nulo,
    Texto(String),
    Expressao(String),
}

/// Escolha que a coluna não aceita.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EscolhaError {
    #[error("NULL como padrão exige uma coluna que aceita NULL")]
    NulaNaoAceita,
    #[error("a expressão do padrão está vazia")]
    ExpressaoVazia,
}

impl Escolha {
    /// A escolha que a coluna já tem: `None` vira NULL numa coluna que aceita NULL e "nenhum" numa
    /// que não aceita.
    pub fn de(coluna: &Coluna) -> Escolha {
        match &coluna.padrao {
            None if coluna.nulo => Escolha::Nulo,
            None => Escolha::Nenhum,
            Some(Padrao::Texto(texto)) => Escolha::Texto(texto.clone()),
            Some(Padrao::Expressao(expressao)) => Escolha::Expressao(expressao.clone()),
        }
    }

    /// Põe a escolha na coluna. Recusa só o que a coluna não aceita: NULL numa coluna NOT NULL. Expressão
    /// vazia entra como `Expressao("")`: a validação a recusa, e a tela a mostra marcada até a pessoa
    /// digitar a expressão. O texto com caractere perigoso também é recusado pela validação.
    pub fn aplicar(&self, coluna: &mut Coluna) -> Result<(), EscolhaError> {
        match self {
            Escolha::Nenhum => coluna.padrao = None,
            Escolha::Nulo if !coluna.nulo => return Err(EscolhaError::NulaNaoAceita),
            Escolha::Nulo => coluna.padrao = None,
            Escolha::Texto(texto) => coluna.padrao = Some(Padrao::Texto(texto.clone())),
            Escolha::Expressao(expressao) => coluna.padrao = Some(Padrao::Expressao(expressao.trim().to_string())),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_diff::testes::coluna;

    #[test]
    fn none_e_null_ou_nenhum_conforme_a_coluna_aceita_null() {
        let mut c = coluna("a", "int");
        c.nulo = true;
        assert_eq!(Escolha::de(&c), Escolha::Nulo);
        c.nulo = false;
        assert_eq!(Escolha::de(&c), Escolha::Nenhum);
        c.padrao = Some(Padrao::Texto("0".into()));
        assert_eq!(Escolha::de(&c), Escolha::Texto("0".into()));
    }

    #[test]
    fn null_numa_coluna_not_null_e_recusado_sem_mudar_a_coluna() {
        let mut c = coluna("a", "int");
        c.nulo = false;
        c.padrao = Some(Padrao::Texto("1".into()));
        assert_eq!(Escolha::Nulo.aplicar(&mut c), Err(EscolhaError::NulaNaoAceita));
        assert_eq!(c.padrao, Some(Padrao::Texto("1".into())));
    }

    #[test]
    fn nulo_limpa_o_padrao_e_expressao_vazia_fica_marcada() {
        let mut c = coluna("a", "int");
        c.nulo = true;
        c.padrao = Some(Padrao::Texto("1".into()));
        Escolha::Nulo.aplicar(&mut c).unwrap();
        assert_eq!(c.padrao, None);
        // a expressão vazia entra como está: a escolha continua marcada, e a validação a recusa
        Escolha::Expressao("  ".into()).aplicar(&mut c).unwrap();
        assert_eq!(c.padrao, Some(Padrao::Expressao(String::new())));
        assert_eq!(Escolha::de(&c), Escolha::Expressao(String::new()));
        Escolha::Expressao(" uuid() ".into()).aplicar(&mut c).unwrap();
        assert_eq!(c.padrao, Some(Padrao::Expressao("uuid()".into())));
    }

    #[test]
    fn trocar_a_nulidade_acompanha_a_escolha_sem_inventar_padrao() {
        let mut c = coluna("a", "int");
        c.nulo = true;
        assert_eq!(Escolha::de(&c), Escolha::Nulo);
        c.nulo = false;
        assert_eq!(Escolha::de(&c), Escolha::Nenhum);
        assert_eq!(c.padrao, None, "a troca não põe padrão");
        c.nulo = true;
        assert_eq!(Escolha::de(&c), Escolha::Nulo);
        // com padrão, a troca de nulidade não mexe nele
        c.padrao = Some(Padrao::Expressao("uuid()".into()));
        c.nulo = false;
        assert_eq!(Escolha::de(&c), Escolha::Expressao("uuid()".into()));
    }

    #[test]
    fn texto_vazio_e_um_padrao_valido() {
        let mut c = coluna("a", "varchar(10)");
        Escolha::Texto(String::new()).aplicar(&mut c).unwrap();
        assert_eq!(c.padrao, Some(Padrao::Texto(String::new())));
        Escolha::Nenhum.aplicar(&mut c).unwrap();
        assert_eq!(c.padrao, None);
    }
}
