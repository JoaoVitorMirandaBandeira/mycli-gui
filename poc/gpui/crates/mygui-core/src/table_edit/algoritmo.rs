//! Algoritmo que o servidor usa para cada mudança do `ALTER` (#35): `Instantaneo` (INSTANT),
//! `NoLugar` (INPLACE) ou `CopiaTabela` (COPY). O `ALTER` inteiro usa o pior nível entre as
//! mudanças. Na dúvida responde `CopiaTabela`: nunca promete `Instantaneo` sem regra conhecida.
//!
//! As regras do MySQL 8.4 foram conferidas contra um servidor real (testes de integração em
//! `mygui-db`). As regras das demais versões vêm das páginas "Online DDL Operations" do MySQL e
//! "Online DDL" do MariaDB, ainda sem conferência contra esses servidores: onde o nível difere do
//! MySQL 8.4 verificado, a resposta conservadora é `CopiaTabela`. Versões anteriores ao MySQL 5.7
//! e ao MariaDB 10.3 também são `CopiaTabela`: não há regra conhecida para elas.
use super::alterar::{Mudanca, Nulidade, Operacao, Prefixo, Tipo};

/// Do mais barato para o mais caro: a ordem derivada é a ordem de comparação. `PodeCopiar` é a
/// resposta quando depende de um dado que o editor não tem (o conjunto de caracteres de um VARCHAR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Nivel {
    Instantaneo,
    NoLugar,
    PodeCopiar,
    CopiaTabela,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Servidor {
    MySql,
    MariaDb,
}

/// Versão do servidor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Versao {
    pub servidor: Servidor,
    pub maior: u16,
    pub menor: u16,
    pub patch: u16,
}

impl Versao {
    pub const fn mysql(maior: u16, menor: u16, patch: u16) -> Versao {
        Versao { servidor: Servidor::MySql, maior, menor, patch }
    }

    pub const fn mariadb(maior: u16, menor: u16, patch: u16) -> Versao {
        Versao { servidor: Servidor::MariaDb, maior, menor, patch }
    }

    /// Esta versão é a `(maior, menor, patch)` dada ou mais nova.
    fn desde(&self, maior: u16, menor: u16, patch: u16) -> bool {
        (self.maior, self.menor, self.patch) >= (maior, menor, patch)
    }

    /// Anterior ao MySQL 5.7 ou ao MariaDB 10.3, sem regra conhecida.
    fn sem_regra(&self) -> bool {
        match self.servidor {
            Servidor::MySql => !self.desde(5, 7, 0),
            Servidor::MariaDb => !self.desde(10, 3, 0),
        }
    }

    /// `ALTER TABLE ... RENAME INDEX old TO new` existe no MySQL 5.7+ e no MariaDB 10.5.2+.
    pub(super) fn suporta_rename_index(&self) -> bool {
        match self.servidor {
            Servidor::MySql => self.desde(5, 7, 0),
            Servidor::MariaDb => self.desde(10, 5, 2),
        }
    }

    /// `ALTER TABLE ... RENAME COLUMN old TO new` existe no MySQL 8.0.3+ e no MariaDB 10.5.2+.
    pub(super) fn suporta_rename_coluna(&self) -> bool {
        match self.servidor {
            Servidor::MySql => self.desde(8, 0, 3),
            Servidor::MariaDb => self.desde(10, 5, 2),
        }
    }

    fn rotulo(&self) -> String {
        let nome = match self.servidor {
            Servidor::MySql => "MySQL",
            Servidor::MariaDb => "MariaDB",
        };
        format!("{nome} {}.{}.{}", self.maior, self.menor, self.patch)
    }
}

/// Nível do `ALTER` e o motivo, em português.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Algoritmo {
    pub nivel: Nivel,
    pub motivo: String,
}

/// Pior nível entre as mudanças, com o motivo da primeira mudança que chega a esse nível. Sem
/// mudança, `Instantaneo`.
pub fn algoritmo(mudancas: &[Mudanca], versao: Versao) -> Algoritmo {
    let mut pior: Option<Algoritmo> = None;
    for m in mudancas {
        let a = avalia(m, versao);
        if pior.as_ref().is_none_or(|p| a.nivel > p.nivel) {
            pior = Some(a);
        }
    }
    pior.unwrap_or_else(|| Algoritmo { nivel: Nivel::Instantaneo, motivo: "sem mudança a aplicar".into() })
}

fn resposta(nivel: Nivel, versao: Versao, motivo: &str) -> Algoritmo {
    Algoritmo { nivel, motivo: format!("{}: {motivo}", versao.rotulo()) }
}

fn instantaneo(versao: Versao, motivo: &str) -> Algoritmo {
    // A regra não cobre ROW_FORMAT=COMPRESSED nem o limite de alterações instantâneas por tabela.
    let ressalva = "confira ROW_FORMAT=COMPRESSED e o limite de alterações instantâneas da tabela";
    resposta(Nivel::Instantaneo, versao, &format!("{motivo}; {ressalva}"))
}

fn no_lugar(versao: Versao, motivo: &str) -> Algoritmo {
    resposta(Nivel::NoLugar, versao, motivo)
}

fn copia(versao: Versao, motivo: &str) -> Algoritmo {
    resposta(Nivel::CopiaTabela, versao, motivo)
}

fn pode_copiar(versao: Versao, motivo: &str) -> Algoritmo {
    resposta(Nivel::PodeCopiar, versao, motivo)
}

fn avalia(m: &Mudanca, v: Versao) -> Algoritmo {
    if !m.motor_innodb {
        return copia(v, "o motor não é InnoDB: nenhuma regra de INSTANT ou INPLACE é garantida");
    }
    if v.sem_regra() {
        return copia(v, "versão anterior às regras conhecidas (MySQL 5.7 ou MariaDB 10.3)");
    }
    match &m.operacao {
        Operacao::AdicionarColuna { no_fim, gerada, armazenada, auto_incremento, padrao_expressao } => {
            // "Adding a stored generated column": o servidor calcula e grava cada linha.
            if *gerada && *armazenada {
                return copia(v, "coluna gerada armazenada é calculada e gravada em cópia da tabela");
            }
            // "Adding a virtual generated column": sem cópia, mas sem regra INSTANT conhecida.
            if *gerada {
                return no_lugar(v, "coluna gerada virtual é adicionada sem copiar, sem INSTANT conhecido");
            }
            // Padrão por expressão e AUTO_INCREMENT: tratados como cópia por cautela.
            if *padrao_expressao {
                return copia(v, "padrão por expressão: tratado como cópia por cautela");
            }
            if *auto_incremento {
                return copia(v, "AUTO_INCREMENT numa coluna nova: tratado como cópia por cautela");
            }
            // Tabela com FULLTEXT exige cópia para ADD COLUMN comum no MySQL 8.4 verificado.
            if m.tabela_fulltext {
                return copia(v, "\"Adding a column\": com índice FULLTEXT, reconstrói a tabela por cópia");
            }
            // "Adding a column": INSTANT no fim desde MySQL 8.0.12 e em qualquer posição desde 8.0.29;
            // no MariaDB, no fim desde 10.3 e em qualquer posição desde 10.4. Fora dessas regras
            // verificadas no 8.4, sem certeza das versões antigas, responde cópia.
            match v.servidor {
                Servidor::MySql if v.desde(8, 0, 29) => {}
                Servidor::MySql if v.desde(8, 0, 12) && *no_fim => {}
                Servidor::MariaDb if v.desde(10, 4, 0) => {}
                Servidor::MariaDb if v.desde(10, 3, 0) && *no_fim => {}
                _ => {
                    return copia(v, "\"Adding a column\": posição fora da regra instantânea verificada; cópia");
                }
            }
            instantaneo(v, "\"Adding a column\": ADD COLUMN de coluna comum é instantâneo aqui")
        }
        Operacao::RemoverColuna { indexada } => {
            // Em tabela com FULLTEXT, DROP COLUMN exige cópia no MySQL 8.4 verificado.
            if m.tabela_fulltext {
                return copia(v, "\"Dropping a column\": com índice FULLTEXT, reconstrói a tabela por cópia");
            }
            // "Dropping a column": INSTANT desde MySQL 8.0.29 (MariaDB 10.4), fora de índice.
            let instantanea = !indexada
                && match v.servidor {
                    Servidor::MySql => v.desde(8, 0, 29),
                    Servidor::MariaDb => v.desde(10, 4, 0),
                };
            if instantanea {
                instantaneo(v, "\"Dropping a column\": coluna fora de índice é instantânea nesta versão")
            } else if *indexada {
                no_lugar(v, "\"Dropping a column\": coluna em índice reconstrói a tabela sem copiar")
            } else {
                copia(v, "\"Dropping a column\": versão fora da regra instantânea verificada; cópia")
            }
        }
        Operacao::RenomearColuna { indexada } => {
            // "Renaming a column": INSTANT no MySQL 8.0.29+ fora de índice e de chave. Em MariaDB
            // ou versão antiga a mesma regra não foi verificada: responder cópia.
            if !indexada && !m.tabela_fulltext && v.servidor == Servidor::MySql && v.desde(8, 0, 29) {
                instantaneo(v, "\"Renaming a column\": coluna fora de índice é instantânea nesta versão")
            } else if *indexada || m.tabela_fulltext {
                no_lugar(v, "\"Renaming a column\": feito sem copiar, mas não é instantâneo aqui")
            } else {
                copia(v, "\"Renaming a column\": versão fora da regra instantânea verificada; cópia")
            }
        }
        Operacao::AlterarColuna { tipo, nulidade, padrao, gerada, collation, auto_incremento, outro, posicao } => {
            // "Changing the column data type": troca de tipo reescreve cada valor.
            if let Tipo::Trocado = tipo {
                return copia(v, "\"Changing the column data type\": troca de tipo reescreve a tabela");
            }
            // Coluna gerada: a expressão ou o armazenamento mudam o valor de cada linha.
            if *gerada {
                return copia(v, "coluna gerada com expressão ou armazenamento trocados: tratado como cópia");
            }
            // "Changing the column character set": collation nova reconverte o texto.
            if *collation {
                return copia(v, "\"Changing the column character set\": troca de collation reconverte o texto");
            }
            // AUTO_INCREMENT ligado ou desligado: tratado como cópia por cautela.
            if *auto_incremento {
                return copia(v, "AUTO_INCREMENT ligado ou desligado: tratado como cópia por cautela");
            }
            // Ampliar VARCHAR: copia quando o prefixo de comprimento muda; sem o conjunto, não se sabe.
            match tipo {
                Tipo::VarcharAmpliado { prefixo: Prefixo::Muda } => {
                    return copia(
                        v,
                        "\"Changing the column data type\": ampliar VARCHAR passa de 255 bytes e muda o prefixo de tamanho",
                    );
                }
                Tipo::VarcharAmpliado { prefixo: Prefixo::Desconhecido } => {
                    return pode_copiar(
                        v,
                        "\"Changing the column data type\": ampliar VARCHAR num conjunto de caracteres que o editor não conhece: pode passar de 255 bytes",
                    );
                }
                _ => {}
            }
            match nulidade {
                Nulidade::Igual => {}
                Nulidade::ParaNaoNulo => {
                    if m.tabela_fulltext {
                        return copia(
                            v,
                            "\"Making a column NOT NULL\": com índice FULLTEXT, reconstrói a tabela por cópia",
                        );
                    }
                    // "Making a column NOT NULL": reconstrói a tabela, sem copiar por completo.
                    return no_lugar(v, "\"Making a column NOT NULL\": reconstrói a tabela, sem cópia completa");
                }
                Nulidade::ParaNulo => {
                    if m.tabela_fulltext {
                        return copia(
                            v,
                            "\"Making a column NULL\": com índice FULLTEXT, reconstrói a tabela por cópia",
                        );
                    }
                    // "Making a column NULL": também reconstrói a tabela sem cópia completa no MySQL 8.4.
                    return no_lugar(v, "\"Making a column NULL\": reconstrói a tabela, sem cópia completa");
                }
            }
            if *posicao {
                if m.tabela_fulltext {
                    return copia(v, "\"Reordering columns\": com índice FULLTEXT, reconstrói a tabela por cópia");
                }
                // "Reordering columns": reconstrói a tabela, sem cópia completa.
                return no_lugar(v, "\"Reordering columns\": a mudança de posição reconstrói a tabela");
            }
            if let Tipo::VarcharAmpliado { prefixo: Prefixo::Igual } = tipo
                && !*padrao
                && !*outro
            {
                return no_lugar(
                    v,
                    "\"Changing the column data type\": ampliar VARCHAR sem mudar o prefixo de tamanho: feito sem copiar a tabela, mas não é instantâneo",
                );
            }
            if *padrao || *outro || matches!(tipo, Tipo::VarcharAmpliado { .. }) {
                return no_lugar(v, "alteração de padrão, comentário ou VARCHAR coberto: reconstrói sem copiar");
            }
            copia(v, "alteração de coluna sem regra conhecida: tratada como cópia")
        }
        Operacao::AdicionarIndice { primario, especial } => {
            // "Adding a primary key" e "Adding FULLTEXT index": tratados como cópia por cautela.
            if *primario {
                copia(v, "\"Adding a primary key\": tratado como cópia por cautela")
            } else if *especial {
                copia(v, "\"Adding FULLTEXT index\" ou SPATIAL: tratado como cópia por cautela")
            } else {
                // "Adding a secondary index": in-place, sem reconstruir a tabela.
                no_lugar(v, "\"Adding a secondary index\": criado sem copiar a tabela")
            }
        }
        Operacao::RemoverIndice { primario } => {
            if *primario {
                // "Dropping a primary key": sem nova chave, reconstrói a tabela por cópia.
                copia(v, "\"Dropping a primary key\" sem nova chave: reconstrói a tabela por cópia")
            } else {
                // "Dropping an index": in-place, sem reconstruir a tabela.
                no_lugar(v, "\"Dropping an index\": feito sem copiar a tabela")
            }
        }
        Operacao::AlterarIndice { primario, especial } => {
            if *primario || *especial {
                copia(v, "chave primária ou índice FULLTEXT/SPATIAL trocado: tratado como cópia")
            } else {
                no_lugar(v, "índice trocado sem copiar a tabela")
            }
        }
        Operacao::RenomearIndice => {
            // "Renaming an index": in-place. RENAME INDEX só existe no MariaDB 10.5.2 ou mais novo;
            // antes disso o SQL cai em DROP INDEX + ADD INDEX, tratado como cópia por cautela.
            if !v.suporta_rename_index() {
                copia(
                    v,
                    "RENAME INDEX só existe no MariaDB 10.5.2 ou mais novo; DROP INDEX + ADD INDEX é cópia por cautela",
                )
            } else {
                no_lugar(v, "\"Renaming an index\": feito sem copiar a tabela")
            }
        }
        Operacao::AdicionarChave | Operacao::AlterarChave => {
            // "Adding a foreign key constraint": com foreign_key_checks ligado (padrão), copia a tabela.
            copia(v, "\"Adding a foreign key constraint\": com foreign_key_checks ligado, copia a tabela")
        }
        Operacao::RemoverChave => no_lugar(v, "\"Dropping a foreign key constraint\": feito sem copiar a tabela"),
        Operacao::OpcoesTabela { motor_ou_charset, comentario } => {
            // Motor ou conjunto de caracteres: reconstrói a tabela por cópia.
            if *motor_ou_charset {
                copia(v, "trocar motor ou conjunto de caracteres reconstrói a tabela por cópia")
            } else if *comentario {
                no_lugar(v, "comentário de tabela é trocado sem copiar a tabela")
            } else {
                copia(v, "opção de tabela sem regra conhecida: tratada como cópia")
            }
        }
        Operacao::RenomearTabela => no_lugar(v, "\"Renaming a table\": feito sem copiar os dados"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::alterar::{Operacao as Op, Tipo};
    use super::*;

    fn muda(operacao: Op) -> Mudanca {
        Mudanca { descricao: String::new(), perde_dados: false, operacao, motor_innodb: true, tabela_fulltext: false }
    }

    fn add(no_fim: bool) -> Op {
        Op::AdicionarColuna {
            no_fim,
            gerada: false,
            armazenada: false,
            auto_incremento: false,
            padrao_expressao: false,
        }
    }

    fn altera(tipo: Tipo) -> Op {
        Op::AlterarColuna {
            tipo,
            nulidade: Nulidade::Igual,
            padrao: false,
            gerada: false,
            collation: false,
            auto_incremento: false,
            outro: false,
            posicao: false,
        }
    }

    fn nivel(m: Mudanca, v: Versao) -> Nivel {
        algoritmo(&[m], v).nivel
    }

    #[test]
    fn add_column_no_mysql_depende_da_versao_e_da_posicao() {
        assert_eq!(nivel(muda(add(true)), Versao::mysql(5, 7, 44)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(add(true)), Versao::mysql(8, 0, 11)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(add(true)), Versao::mysql(8, 0, 12)), Nivel::Instantaneo);
        assert_eq!(nivel(muda(add(false)), Versao::mysql(8, 0, 12)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(add(false)), Versao::mysql(8, 0, 29)), Nivel::Instantaneo);
        assert_eq!(nivel(muda(add(false)), Versao::mysql(8, 4, 0)), Nivel::Instantaneo);
        // MariaDB: a mesma regra só é mantida onde o nível bate com o 8.4 verificado.
        assert_eq!(nivel(muda(add(false)), Versao::mariadb(10, 4, 0)), Nivel::Instantaneo);
        assert_eq!(nivel(muda(add(false)), Versao::mariadb(10, 3, 9)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(add(true)), Versao::mariadb(10, 3, 9)), Nivel::Instantaneo);
    }

    #[test]
    fn add_column_com_auto_increment_ou_padrao_expressao_copia_e_fulltext_nao_e_instantaneo() {
        let v = Versao::mysql(8, 4, 0);
        let ai = Op::AdicionarColuna {
            no_fim: true,
            gerada: false,
            armazenada: false,
            auto_incremento: true,
            padrao_expressao: false,
        };
        let expr = Op::AdicionarColuna {
            no_fim: true,
            gerada: false,
            armazenada: false,
            auto_incremento: false,
            padrao_expressao: true,
        };
        assert_eq!(nivel(muda(ai), v), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(expr), v), Nivel::CopiaTabela);
        let mut com_fulltext = muda(add(true));
        com_fulltext.tabela_fulltext = true;
        assert_eq!(nivel(com_fulltext, v), Nivel::CopiaTabela);
    }

    #[test]
    fn gerada_armazenada_copia_e_virtual_nao_e_instantanea() {
        let v = Versao::mysql(8, 4, 0);
        let stored = Op::AdicionarColuna {
            no_fim: true,
            gerada: true,
            armazenada: true,
            auto_incremento: false,
            padrao_expressao: false,
        };
        let virtual_ = Op::AdicionarColuna {
            no_fim: true,
            gerada: true,
            armazenada: false,
            auto_incremento: false,
            padrao_expressao: false,
        };
        assert_eq!(nivel(muda(stored), v), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(virtual_), v), Nivel::NoLugar);
    }

    #[test]
    fn drop_column_instantaneo_so_fora_de_indice_e_a_partir_de_8029() {
        let drop = |indexada| Op::RemoverColuna { indexada };
        assert_eq!(nivel(muda(drop(false)), Versao::mysql(8, 0, 28)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(drop(false)), Versao::mysql(8, 0, 29)), Nivel::Instantaneo);
        assert_eq!(nivel(muda(drop(true)), Versao::mysql(8, 0, 29)), Nivel::NoLugar);
        assert_eq!(nivel(muda(drop(false)), Versao::mariadb(10, 3, 9)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(drop(false)), Versao::mariadb(10, 4, 0)), Nivel::Instantaneo);
        let mut fulltext = muda(drop(false));
        fulltext.tabela_fulltext = true;
        assert_eq!(nivel(fulltext, Versao::mysql(8, 4, 0)), Nivel::CopiaTabela);
    }

    #[test]
    fn renomear_coluna_instantaneo_so_fora_de_indice_no_mysql_8029() {
        let ren = |indexada| Op::RenomearColuna { indexada };
        assert_eq!(nivel(muda(ren(false)), Versao::mysql(8, 0, 29)), Nivel::Instantaneo);
        assert_eq!(nivel(muda(ren(true)), Versao::mysql(8, 0, 29)), Nivel::NoLugar);
        assert_eq!(nivel(muda(ren(false)), Versao::mysql(8, 0, 28)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(ren(false)), Versao::mariadb(10, 6, 0)), Nivel::CopiaTabela);
        let mut fulltext = muda(ren(false));
        fulltext.tabela_fulltext = true;
        assert_eq!(nivel(fulltext, Versao::mysql(8, 4, 0)), Nivel::NoLugar);
    }

    #[test]
    fn troca_de_tipo_collation_auto_increment_e_varchar_grande_copiam() {
        let v = Versao::mysql(8, 4, 0);
        assert_eq!(nivel(muda(altera(Tipo::Trocado)), v), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(altera(Tipo::VarcharAmpliado { prefixo: Prefixo::Muda })), v), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(altera(Tipo::VarcharAmpliado { prefixo: Prefixo::Igual })), v), Nivel::NoLugar);
        assert_eq!(nivel(muda(altera(Tipo::VarcharAmpliado { prefixo: Prefixo::Desconhecido })), v), Nivel::PodeCopiar);
        let collation = Op::AlterarColuna {
            tipo: Tipo::Igual,
            nulidade: Nulidade::Igual,
            padrao: false,
            gerada: false,
            collation: true,
            auto_incremento: false,
            outro: false,
            posicao: false,
        };
        assert_eq!(nivel(muda(collation), v), Nivel::CopiaTabela);
        let ligar_ai = Op::AlterarColuna {
            tipo: Tipo::Igual,
            nulidade: Nulidade::Igual,
            padrao: false,
            gerada: false,
            collation: false,
            auto_incremento: true,
            outro: false,
            posicao: false,
        };
        assert_eq!(nivel(muda(ligar_ai), v), Nivel::CopiaTabela);
    }

    #[test]
    fn nulo_posicao_e_comentario_reconstroem_sem_copia_e_mensagem_diz_isso() {
        let v = Versao::mysql(8, 4, 0);
        let com_nulidade = |nulidade| Op::AlterarColuna {
            tipo: Tipo::Igual,
            nulidade,
            padrao: false,
            gerada: false,
            collation: false,
            auto_incremento: false,
            outro: false,
            posicao: false,
        };
        let para_nao_nulo = algoritmo(&[muda(com_nulidade(Nulidade::ParaNaoNulo))], v);
        assert_eq!(para_nao_nulo.nivel, Nivel::NoLugar);
        assert!(para_nao_nulo.motivo.contains("NOT NULL"), "{}", para_nao_nulo.motivo);
        assert!(para_nao_nulo.motivo.contains("reconstrói"), "{}", para_nao_nulo.motivo);

        let para_nulo = algoritmo(&[muda(com_nulidade(Nulidade::ParaNulo))], v);
        assert_eq!(para_nulo.nivel, Nivel::NoLugar);
        assert!(para_nulo.motivo.contains("column NULL"), "{}", para_nulo.motivo);
        assert!(!para_nulo.motivo.contains("NOT NULL"), "{}", para_nulo.motivo);
        assert!(para_nulo.motivo.contains("reconstrói"), "{}", para_nulo.motivo);
    }

    #[test]
    fn fulltext_exige_copia_para_alterar_nulidade_ou_posicao() {
        let v = Versao::mysql(8, 4, 0);
        for (nulidade, posicao) in
            [(Nulidade::ParaNaoNulo, false), (Nulidade::ParaNulo, false), (Nulidade::Igual, true)]
        {
            let op = Op::AlterarColuna {
                tipo: Tipo::Igual,
                nulidade,
                padrao: false,
                gerada: false,
                collation: false,
                auto_incremento: false,
                outro: false,
                posicao,
            };
            let mut m = muda(op);
            m.tabela_fulltext = true;
            let a = algoritmo(&[m], v);
            assert_eq!(a.nivel, Nivel::CopiaTabela);
            assert!(a.motivo.contains("FULLTEXT"), "{}", a.motivo);
        }
    }

    #[test]
    fn outros_verbos_em_tabela_fulltext_mantem_o_nivel_verificado() {
        let v = Versao::mysql(8, 4, 0);
        let virtual_ = Op::AdicionarColuna {
            no_fim: true,
            gerada: true,
            armazenada: false,
            auto_incremento: false,
            padrao_expressao: false,
        };
        let mut m = muda(virtual_);
        m.tabela_fulltext = true;
        assert_eq!(nivel(m, v), Nivel::NoLugar);
        let mut rename = muda(Op::RenomearColuna { indexada: false });
        rename.tabela_fulltext = true;
        assert_eq!(nivel(rename, v), Nivel::NoLugar);
        let mut comment = muda(Op::AlterarColuna {
            tipo: Tipo::Igual,
            nulidade: Nulidade::Igual,
            padrao: false,
            gerada: false,
            collation: false,
            auto_incremento: false,
            outro: true,
            posicao: false,
        });
        comment.tabela_fulltext = true;
        assert_eq!(nivel(comment, v), Nivel::NoLugar);
    }

    #[test]
    fn sem_regra_conhecida_copia_nunca_instantaneo() {
        // Alteração de coluna que nenhum caso cobre: cópia, nunca INSTANT.
        assert_eq!(nivel(muda(altera(Tipo::Igual)), Versao::mysql(8, 4, 0)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(add(true)), Versao::mysql(5, 6, 50)), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(add(true)), Versao::mariadb(10, 2, 0)), Nivel::CopiaTabela);
    }

    #[test]
    fn chave_primaria_e_fk_copiam_e_indice_secundario_nao() {
        let v = Versao::mysql(8, 4, 0);
        assert_eq!(nivel(muda(Op::AlterarIndice { primario: true, especial: false }), v), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(Op::RemoverIndice { primario: true }), v), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(Op::AdicionarIndice { primario: false, especial: false }), v), Nivel::NoLugar);
        assert_eq!(nivel(muda(Op::AdicionarChave), v), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(Op::AlterarChave), v), Nivel::CopiaTabela);
        assert_eq!(nivel(muda(Op::RemoverChave), v), Nivel::NoLugar);
    }

    #[test]
    fn renomear_indice_no_mariadb_antigo_nao_roda() {
        let antigo = algoritmo(&[muda(Op::RenomearIndice)], Versao::mariadb(10, 4, 0));
        assert_eq!(antigo.nivel, Nivel::CopiaTabela);
        assert!(antigo.motivo.contains("10.5.2"), "{}", antigo.motivo);
        assert_eq!(nivel(muda(Op::RenomearIndice), Versao::mariadb(10, 5, 2)), Nivel::NoLugar);
    }

    #[test]
    fn motor_que_nao_e_innodb_copia_sempre() {
        let mut m = muda(add(true));
        m.motor_innodb = false;
        assert_eq!(nivel(m, Versao::mysql(8, 4, 0)), Nivel::CopiaTabela);
    }

    #[test]
    fn alteracao_inteira_pega_o_pior_nivel_e_o_motivo_dele() {
        let instantanea = muda(add(true));
        let copia_tipo = muda(altera(Tipo::Trocado));
        let a = algoritmo(&[instantanea, copia_tipo], Versao::mysql(8, 4, 0));
        assert_eq!(a.nivel, Nivel::CopiaTabela);
        assert!(a.motivo.contains("tipo"), "{}", a.motivo);
    }

    #[test]
    fn sem_mudanca_e_instantaneo() {
        assert_eq!(algoritmo(&[], Versao::mysql(8, 4, 0)).nivel, Nivel::Instantaneo);
    }
}
