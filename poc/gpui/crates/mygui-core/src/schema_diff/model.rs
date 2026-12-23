//! Modelo de um banco para comparar schemas (#37): tabelas, colunas, índices, chaves
//! estrangeiras, views e rotinas, com o texto que o servidor mostra. Nada aqui fala com o banco:
//! quem lê `information_schema` monta estes tipos.

/// Um banco: tabelas e objetos de código (views e rotinas).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Banco {
    pub tabelas: Vec<Tabela>,
    pub codigo: Vec<Codigo>,
}

/// Tabela com motor, conjunto de caracteres padrão e filhos, na ordem do servidor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tabela {
    pub nome: String,
    pub engine: String,
    pub charset: String,
    pub collation: String,
    pub comentario: String,
    pub colunas: Vec<Coluna>,
    pub indices: Vec<Indice>,
    /// Nomes de índices que o servidor marca como invisíveis/Ignored (ou de expressão): não
    /// entram na comparação nem no script, e o mesmo nome fica de fora nos dois bancos.
    pub indices_nao_comparados: Vec<String>,
    pub chaves_estrangeiras: Vec<ChaveEstrangeira>,
}

/// Coluna. `tipo` e `extra` são copiados como o servidor mostra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coluna {
    pub nome: String,
    /// `column_type` do servidor (`int(10) unsigned`, `varchar(80)`…).
    pub tipo: String,
    pub nulo: bool,
    /// `None` quando a coluna não tem padrão.
    pub padrao: Option<Padrao>,
    /// Atributos extras (`auto_increment`, `on update current_timestamp()`).
    pub extra: String,
    pub comentario: String,
    pub collation: Option<String>,
    pub gerada: Option<ColunaGerada>,
}

/// Coluna gerada: `GENERATED ALWAYS AS (expressao)`, armazenada (`STORED`) ou não (`VIRTUAL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColunaGerada {
    pub expressao: String,
    pub armazenada: bool,
}

/// Padrão de uma coluna: `Texto` é o valor (sem aspas); `Expressao` é SQL copiado como está.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Padrao {
    Texto(String),
    Expressao(String),
}

impl Padrao {
    /// Lê o `COLUMN_DEFAULT` como o servidor mostra. `None` (NULL do servidor) é "sem padrão".
    ///
    /// - MariaDB: texto vem entre aspas (tirar as aspas e dobrar `''`); NULL sem aspas é "sem
    ///   padrão"; sem aspas e não numérico é expressão (`uuid()`, `current_timestamp()`); número
    ///   sem aspas (`0`) é texto.
    /// - MySQL: o valor vem cru, sem aspas, sem trim. Só `None` é "sem padrão", então o texto
    ///   `NULL` é `Texto`. Expressão traz `DEFAULT_GENERATED` no `extra` (MySQL 8.0.13+); sem essa
    ///   marca, só `CURRENT_TIMESTAMP[(n)]` em datetime/timestamp ou literal de bit em bit é SQL.
    ///   Padrão literal de `binary`/`varbinary` não chega aqui: o `information_schema` corta o valor
    ///   no primeiro byte zero, então quem lê o servidor pega esse padrão do `SHOW CREATE TABLE`.
    pub fn do_servidor(bruto: Option<&str>, extra: &str, tipo: &str, mariadb: bool) -> Option<Padrao> {
        let bruto = bruto?;
        if !mariadb {
            let gerado = extra.split_whitespace().any(|t| t.eq_ignore_ascii_case("DEFAULT_GENERATED"));
            let minusculo = bruto.to_ascii_lowercase();
            let tipo = tipo.split(['(', ' ']).next().unwrap_or_default();
            let temporal = (tipo.eq_ignore_ascii_case("datetime") || tipo.eq_ignore_ascii_case("timestamp"))
                && minusculo.strip_prefix("current_timestamp").is_some_and(|resto| {
                    resto.is_empty()
                        || resto == "()"
                        || resto
                            .strip_prefix('(')
                            .and_then(|r| r.strip_suffix(')'))
                            .is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'0'..=b'6'))
                });
            let bit = tipo.eq_ignore_ascii_case("bit")
                && minusculo
                    .strip_prefix("b'")
                    .and_then(|r| r.strip_suffix('\''))
                    .is_some_and(|bits| !bits.is_empty() && bits.bytes().all(|b| matches!(b, b'0' | b'1')));
            let expressao = gerado || temporal || bit;
            return Some(if expressao {
                Padrao::Expressao(bruto.to_string())
            } else {
                Padrao::Texto(bruto.to_string())
            });
        }
        let texto = bruto.trim();
        if let Some(dentro) = texto.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
            return Some(Padrao::Texto(dentro.replace("''", "'")));
        }
        if texto.eq_ignore_ascii_case("NULL") {
            return None;
        }
        let expressao = texto.parse::<f64>().is_err();
        Some(if expressao { Padrao::Expressao(texto.to_string()) } else { Padrao::Texto(texto.to_string()) })
    }
}

/// Índice. `PRIMARY` é a chave primária; `tipo` é `BTREE`, `HASH`, `FULLTEXT` ou `SPATIAL`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indice {
    pub nome: String,
    pub unico: bool,
    pub tipo: String,
    pub colunas: Vec<ColunaIndice>,
}

/// Coluna de um índice, com prefixo (`col(10)`) e ordem descendente.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColunaIndice {
    pub nome: String,
    pub prefixo: Option<u32>,
    pub desc: bool,
}

/// Chave estrangeira. Só FKs no mesmo banco: `tabela_ref` é o nome da tabela referenciada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChaveEstrangeira {
    pub nome: String,
    pub colunas: Vec<String>,
    pub tabela_ref: String,
    pub colunas_ref: Vec<String>,
    /// `CASCADE`, `RESTRICT`, `NO ACTION`… ou vazio.
    pub on_delete: String,
    pub on_update: String,
}

/// Tipo de objeto de código.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoCodigo {
    View,
    Procedure,
    Function,
}

impl TipoCodigo {
    /// Palavra usada em `DROP` e `CREATE`.
    pub fn palavra(self) -> &'static str {
        match self {
            TipoCodigo::View => "VIEW",
            TipoCodigo::Procedure => "PROCEDURE",
            TipoCodigo::Function => "FUNCTION",
        }
    }
}

/// View ou rotina. `definicao` é a instrução `CREATE` completa, como o `SHOW CREATE` mostra, mas
/// sem o qualificador do banco (`` `banco`. ``): o script roda no banco de destino, não no de origem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Codigo {
    pub tipo: TipoCodigo,
    pub nome: String,
    pub definicao: String,
}

#[cfg(test)]
pub(crate) mod testes {
    //! Construtores de fixtures sintéticas para os testes do módulo.
    use super::*;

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
            collation: "utf8mb4_general_ci".into(),
            comentario: String::new(),
            colunas,
            indices: vec![],
            indices_nao_comparados: vec![],
            chaves_estrangeiras: vec![],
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

    pub fn chave(nome: &str, colunas: &[&str], tabela_ref: &str, colunas_ref: &[&str]) -> ChaveEstrangeira {
        ChaveEstrangeira {
            nome: nome.into(),
            colunas: colunas.iter().map(|c| (*c).into()).collect(),
            tabela_ref: tabela_ref.into(),
            colunas_ref: colunas_ref.iter().map(|c| (*c).into()).collect(),
            on_delete: "RESTRICT".into(),
            on_update: "RESTRICT".into(),
        }
    }

    #[test]
    fn literais_mysql_nao_viram_expressoes_por_prefixo() {
        for literal in ["0x1A", "x'1A'", "b'1", "b'1'", "now(x", "now()", "current_timestamp_x", "CURRENT_TIMESTAMP"] {
            assert_eq!(
                Padrao::do_servidor(Some(literal), "", "varchar(80)", false),
                Some(Padrao::Texto(literal.into())),
                "{literal}"
            );
        }
    }

    #[test]
    fn expressoes_mysql_exigem_marca_ou_excecao_inteira_do_tipo() {
        for tipo in ["datetime", "TIMESTAMP(6)"] {
            for valor in ["CURRENT_TIMESTAMP", "current_timestamp()", "CURRENT_TIMESTAMP(0)", "current_timestamp(6)"] {
                assert_eq!(
                    Padrao::do_servidor(Some(valor), "", tipo, false),
                    Some(Padrao::Expressao(valor.into())),
                    "{tipo}: {valor}"
                );
            }
            for valor in [
                "current_timestamp_x",
                "current_timestamp(7)",
                "current_timestamp(1)x",
                "current_timestamp(x)",
                "now(x",
            ] {
                assert_eq!(
                    Padrao::do_servidor(Some(valor), "", tipo, false),
                    Some(Padrao::Texto(valor.into())),
                    "{tipo}: {valor}"
                );
            }
        }
        for valor in ["b'0'", "B'101'"] {
            assert_eq!(Padrao::do_servidor(Some(valor), "", "BIT(3)", false), Some(Padrao::Expressao(valor.into())));
        }
        for valor in ["b'1", "b'2'", "b'1'x", "b''"] {
            assert_eq!(Padrao::do_servidor(Some(valor), "", "bit", false), Some(Padrao::Texto(valor.into())));
        }
        for valor in ["(uuid())", "0x1A", "x'1A'", "now()"] {
            assert_eq!(
                Padrao::do_servidor(Some(valor), "default_generated", "varchar(80)", false),
                Some(Padrao::Expressao(valor.into()))
            );
        }
    }

    #[test]
    fn padrao_do_mariadb_e_do_mysql() {
        let texto = |s: &str| Some(Padrao::Texto(s.into()));
        let expr = |s: &str| Some(Padrao::Expressao(s.into()));
        let mysql = |b: Option<&str>, extra: &str| Padrao::do_servidor(b, extra, "varchar(80)", false);
        let maria = |b: Option<&str>| Padrao::do_servidor(b, "", "varchar(80)", true);
        // MariaDB: texto entre aspas; número e expressão sem aspas
        assert_eq!(maria(Some("'abc'")), texto("abc"));
        assert_eq!(maria(Some("'it''s'")), texto("it's"));
        assert_eq!(maria(Some("'NULL'")), texto("NULL"));
        assert_eq!(maria(Some("''")), texto(""));
        assert_eq!(maria(Some("0")), texto("0"));
        assert_eq!(maria(Some("current_timestamp()")), expr("current_timestamp()"));
        assert_eq!(maria(Some("uuid()")), expr("uuid()"));
        assert_eq!(maria(None), None);
        assert_eq!(maria(Some("NULL")), None);
        // MySQL: texto cru; expressão marcada ou exceção para o tipo
        assert_eq!(mysql(Some("abc"), ""), texto("abc"));
        assert_eq!(mysql(Some("0"), ""), texto("0"));
        assert_eq!(Padrao::do_servidor(Some("CURRENT_TIMESTAMP"), "", "timestamp", false), expr("CURRENT_TIMESTAMP"));
        assert_eq!(mysql(Some("(uuid())"), "DEFAULT_GENERATED"), expr("(uuid())"));
        assert_eq!(mysql(Some("(vazio)"), ""), texto("(vazio)"));
        assert_eq!(Padrao::do_servidor(Some("b'0'"), "", "bit(1)", false), expr("b'0'"));
        assert_eq!(mysql(Some("uuid()"), "DEFAULT_GENERATED"), expr("uuid()"));
        assert_eq!(mysql(None, ""), None);
        // MySQL não tira aspas nem faz trim: o valor é o que o servidor mostra
        assert_eq!(mysql(Some("'abc'"), ""), texto("'abc'"));
        assert_eq!(mysql(Some(" x "), ""), texto(" x "));
        assert_eq!(mysql(Some("NULL"), ""), texto("NULL"));
    }
}
