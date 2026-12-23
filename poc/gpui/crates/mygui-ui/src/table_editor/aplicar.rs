//! Aplicar a edição (#35) sem interface: confere se a tabela ainda é a que foi lida, executa as
//! instruções que a pessoa confirmou e, se parar no meio, relê a tabela para dizer o que ficou.
//! Não sabe de janela nem de conexão: quem chama fornece o `Destino` (a real usa `mygui_db`; os
//! testes usam um falso).
use std::sync::Arc;

use mygui_db::alteracao::{Cancelamento, executar};
use mygui_db::{ConnInfo, DbError, LeituraTabela, Session};

/// Destino real: abre conexões no banco da edição. Cada leitura e cada execução usa uma conexão
/// própria; a execução guarda o id da sua conexão em `cancel`, para o botão de cancelar.
pub struct Servidor {
    pub info: ConnInfo,
    pub db: String,
    pub cancel: Arc<Cancelamento>,
}

impl Destino for Servidor {
    fn ler(&mut self, tabela: &str) -> Result<Option<LeituraTabela>, String> {
        let mut s = Session::connect(&self.info).map_err(|e| e.to_string())?;
        s.ler_tabela(&self.db, tabela).map_err(|e| e.to_string())
    }

    fn executar(&mut self, instrucoes: &[String]) -> Result<usize, Falha> {
        executar(&self.info, &self.db, instrucoes, &self.cancel).map_err(|p| Falha {
            aplicadas: p.aplicadas,
            cancelada: matches!(p.erro, DbError::Cancelled),
            mensagem: p.erro.to_string(),
            incerta: p.incerta,
        })
    }
}

/// Onde a tabela está e onde as instruções rodam.
pub trait Destino {
    /// Relê a tabela `tabela` do banco. `None` quando ela não existe.
    fn ler(&mut self, tabela: &str) -> Result<Option<LeituraTabela>, String>;
    /// Roda as instruções em ordem, parando na primeira falha.
    fn executar(&mut self, instrucoes: &[String]) -> Result<usize, Falha>;
}

/// Parada no meio: `aplicadas` instruções passaram antes do erro. `incerta` quando a conexão caiu
/// durante uma instrução: ela pode ou não ter sido aplicada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Falha {
    pub aplicadas: usize,
    pub mensagem: String,
    pub cancelada: bool,
    pub incerta: bool,
}

/// O que aconteceu com a aplicação. Em todos os casos com conexão, a tabela é relida.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Desfecho {
    /// Tudo rodou. `tabela` é a tabela relida (ou o motivo de não ter conseguido reler).
    Aplicada { tabela: Result<Option<LeituraTabela>, String> },
    /// A tabela mudou desde a leitura (ou sumiu): nada foi executado. `atual` é a tabela agora.
    MudouPorFora { atual: Option<LeituraTabela> },
    /// Parou no meio, ou logo no começo (`aplicadas` zero). `tabela` é o que sobrou. `incerta`:
    /// a conexão caiu numa instrução, e não se sabe se ela foi aplicada.
    Parou {
        aplicadas: usize,
        mensagem: String,
        cancelada: bool,
        incerta: bool,
        tabela: Result<Option<LeituraTabela>, String>,
    },
    /// Não deu nem para conferir a tabela: nada foi executado.
    NaoConferiu(String),
}

/// Aplica `instrucoes`. `base` é a tabela como foi lida quando a edição altera uma existente; ao
/// criar é `None` e não há conferência (o `CREATE` falha se a tabela já existir). `nome_novo` é o
/// nome que a tabela terá no fim.
pub fn aplicar(
    destino: &mut dyn Destino,
    base: Option<&LeituraTabela>,
    nome_novo: &str,
    instrucoes: &[String],
) -> Desfecho {
    if let Some(base) = base {
        match destino.ler(&base.tabela.nome) {
            Err(e) => return Desfecho::NaoConferiu(e),
            Ok(atual) if atual.as_ref() != Some(base) => return Desfecho::MudouPorFora { atual },
            Ok(_) => {}
        }
    }
    match destino.executar(instrucoes) {
        Ok(_) => Desfecho::Aplicada { tabela: destino.ler(nome_novo) },
        Err(falha) if base.is_none() && falha.aplicadas == 0 && !falha.incerta => {
            // criar que falha logo de início não criou nada. Não relê: o nome pode ser de outra
            // tabela que já existia, e ela não é desta edição.
            Desfecho::Parou {
                aplicadas: 0,
                mensagem: falha.mensagem,
                cancelada: falha.cancelada,
                incerta: false,
                tabela: Ok(None),
            }
        }
        Err(falha) => {
            // a primeira instrução é a que renomeia a tabela: depois dela, o nome já é o novo
            let renomeia = base.is_some_and(|b| b.tabela.nome != nome_novo);
            let nome_depois = match base {
                Some(b) if !(renomeia && falha.aplicadas >= 1) => b.tabela.nome.as_str(),
                _ => nome_novo,
            };
            let tabela = match base {
                // a instrução do rename pode ter caído sem resposta: o nome antigo, se existir, diz
                // que não foi; senão, o novo
                Some(b) if falha.incerta && renomeia && falha.aplicadas == 0 => match destino.ler(&b.tabela.nome) {
                    Ok(None) => destino.ler(nome_novo),
                    outro => outro,
                },
                _ => destino.ler(nome_depois),
            };
            Desfecho::Parou {
                aplicadas: falha.aplicadas,
                mensagem: falha.mensagem,
                cancelada: falha.cancelada,
                incerta: falha.incerta,
                tabela,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table_editor::testes::{coluna, tabela};

    fn lida(nome: &str, colunas: &[&str]) -> LeituraTabela {
        let cols = colunas.iter().map(|c| coluna(c, "int")).collect();
        LeituraTabela { tabela: tabela(nome, cols), avisos: vec![], gatilhos: vec![], sobras: Some(vec![]) }
    }

    fn sqls(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("ALTER TABLE `t` /* {i} */;")).collect()
    }

    /// Banco falso: o estado da tabela muda a cada instrução que passa (`passos[i]` é o estado
    /// depois da instrução `i`), e uma instrução pode falhar, ser cancelada ou cair a conexão.
    #[derive(Default)]
    struct Falso {
        estado: Option<LeituraTabela>,
        passos: Vec<LeituraTabela>,
        falha_em: Option<usize>,
        cancela_em: Option<usize>,
        /// Conexão cai na instrução `i`: a instrução pode ou não ter sido aplicada (`passos`).
        cai_em: Option<usize>,
        ler_falha: bool,
        executadas: Vec<String>,
    }

    impl Destino for Falso {
        fn ler(&mut self, tabela: &str) -> Result<Option<LeituraTabela>, String> {
            if self.ler_falha {
                return Err("conexão perdida".into());
            }
            Ok(self.estado.clone().filter(|e| e.tabela.nome == tabela))
        }

        fn executar(&mut self, instrucoes: &[String]) -> Result<usize, Falha> {
            for (i, sql) in instrucoes.iter().enumerate() {
                if self.falha_em == Some(i) {
                    return Err(Falha {
                        aplicadas: i,
                        mensagem: "erro do servidor".into(),
                        cancelada: false,
                        incerta: false,
                    });
                }
                if self.cancela_em == Some(i) {
                    return Err(Falha { aplicadas: i, mensagem: "cancelado".into(), cancelada: true, incerta: false });
                }
                if self.cai_em == Some(i) {
                    // a conexão caiu: se a instrução chegou a rodar, o estado já mudou
                    if let Some(passo) = self.passos.get(i) {
                        self.estado = Some(passo.clone());
                    }
                    return Err(Falha {
                        aplicadas: i,
                        mensagem: "conexão perdida".into(),
                        cancelada: false,
                        incerta: true,
                    });
                }
                self.executadas.push(sql.clone());
                if let Some(passo) = self.passos.get(i) {
                    self.estado = Some(passo.clone());
                }
            }
            Ok(instrucoes.len())
        }
    }

    #[test]
    fn aplica_tudo_e_relê_a_tabela_nova() {
        let base = lida("t", &["a"]);
        let depois = lida("t", &["a", "b"]);
        let mut f = Falso {
            estado: Some(base.clone()),
            passos: vec![lida("t", &["a", "x"]), depois.clone()],
            ..Falso::default()
        };
        let d = aplicar(&mut f, Some(&base), "t", &sqls(2));
        assert_eq!(d, Desfecho::Aplicada { tabela: Ok(Some(depois)) });
        assert_eq!(f.executadas.len(), 2);
    }

    #[test]
    fn tabela_mudada_por_fora_nao_executa_nada() {
        let base = lida("t", &["a"]);
        let mudou = lida("t", &["a", "externa"]);
        let mut f = Falso { estado: Some(mudou.clone()), ..Falso::default() };
        assert_eq!(aplicar(&mut f, Some(&base), "t", &sqls(1)), Desfecho::MudouPorFora { atual: Some(mudou) });
        assert!(f.executadas.is_empty());
    }

    #[test]
    fn tabela_sumida_por_fora_nao_executa_nada() {
        let base = lida("t", &["a"]);
        let mut f = Falso::default();
        assert_eq!(aplicar(&mut f, Some(&base), "t", &sqls(1)), Desfecho::MudouPorFora { atual: None });
        assert!(f.executadas.is_empty());
    }

    #[test]
    fn mudanca_so_de_aviso_ou_gatilho_conta_como_mudanca() {
        let base = lida("t", &["a"]);
        let mut com_aviso = base.clone();
        com_aviso.avisos = vec!["partição".into()];
        let mut f = Falso { estado: Some(com_aviso.clone()), ..Falso::default() };
        assert_eq!(aplicar(&mut f, Some(&base), "t", &sqls(1)), Desfecho::MudouPorFora { atual: Some(com_aviso) });
    }

    #[test]
    fn segunda_instrucao_falha_diz_o_que_passou_e_relê() {
        let base = lida("t", &["a"]);
        let meio = lida("t", &["x"]);
        let mut f =
            Falso { estado: Some(base.clone()), passos: vec![meio.clone()], falha_em: Some(1), ..Falso::default() };
        let d = aplicar(&mut f, Some(&base), "t", &sqls(2));
        assert_eq!(
            d,
            Desfecho::Parou {
                aplicadas: 1,
                mensagem: "erro do servidor".into(),
                cancelada: false,
                incerta: false,
                tabela: Ok(Some(meio)),
            }
        );
    }

    #[test]
    fn primeira_instrucao_falha_nao_aplicou_nada() {
        let base = lida("t", &["a"]);
        let mut f = Falso { estado: Some(base.clone()), falha_em: Some(0), ..Falso::default() };
        let d = aplicar(&mut f, Some(&base), "t", &sqls(2));
        assert!(matches!(d, Desfecho::Parou { aplicadas: 0, ref tabela, .. } if *tabela == Ok(Some(base.clone()))));
    }

    #[test]
    fn cancelado_no_meio_relê_o_que_ficou() {
        let base = lida("t", &["a"]);
        let meio = lida("t", &["x"]);
        let mut f =
            Falso { estado: Some(base.clone()), passos: vec![meio.clone()], cancela_em: Some(1), ..Falso::default() };
        let d = aplicar(&mut f, Some(&base), "t", &sqls(2));
        assert!(
            matches!(d, Desfecho::Parou { aplicadas: 1, cancelada: true, ref tabela, .. } if *tabela == Ok(Some(meio.clone())))
        );
    }

    #[test]
    fn renomeada_na_primeira_e_falha_depois_relê_pelo_nome_novo() {
        let base = lida("pedidos", &["a"]);
        let vendas = lida("vendas", &["a"]);
        let mut f =
            Falso { estado: Some(base.clone()), passos: vec![vendas.clone()], falha_em: Some(1), ..Falso::default() };
        let d = aplicar(&mut f, Some(&base), "vendas", &sqls(2));
        assert!(matches!(d, Desfecho::Parou { aplicadas: 1, ref tabela, .. } if *tabela == Ok(Some(vendas.clone()))));
    }

    #[test]
    fn renomeada_que_falha_na_primeira_relê_pelo_nome_antigo() {
        let base = lida("pedidos", &["a"]);
        let mut f = Falso { estado: Some(base.clone()), falha_em: Some(0), ..Falso::default() };
        let d = aplicar(&mut f, Some(&base), "vendas", &sqls(2));
        assert!(matches!(d, Desfecho::Parou { aplicadas: 0, ref tabela, .. } if *tabela == Ok(Some(base.clone()))));
    }

    #[test]
    fn conexao_caida_na_renomeacao_relê_o_nome_antigo_e_depois_o_novo() {
        let base = lida("pedidos", &["a"]);
        // o rename não chegou ao servidor: o nome antigo continua existindo
        let mut f = Falso { estado: Some(base.clone()), cai_em: Some(0), ..Falso::default() };
        let d = aplicar(&mut f, Some(&base), "vendas", &sqls(2));
        assert!(
            matches!(d, Desfecho::Parou { aplicadas: 0, incerta: true, ref tabela, .. } if *tabela == Ok(Some(base.clone())))
        );
        // o rename chegou e a conexão caiu depois: só o nome novo existe
        let vendas = lida("vendas", &["a"]);
        let mut f =
            Falso { estado: Some(base.clone()), passos: vec![vendas.clone()], cai_em: Some(0), ..Falso::default() };
        let d = aplicar(&mut f, Some(&base), "vendas", &sqls(2));
        assert!(
            matches!(d, Desfecho::Parou { aplicadas: 0, incerta: true, ref tabela, .. } if *tabela == Ok(Some(vendas.clone())))
        );
    }

    #[test]
    fn criar_que_falha_na_primeira_nao_relê_outra_tabela_de_mesmo_nome() {
        let outra = lida("clientes", &["x"]);
        let mut f = Falso { estado: Some(outra), falha_em: Some(0), ..Falso::default() };
        let d = aplicar(&mut f, None, "clientes", &sqls(1));
        assert_eq!(
            d,
            Desfecho::Parou {
                aplicadas: 0,
                mensagem: "erro do servidor".into(),
                cancelada: false,
                incerta: false,
                tabela: Ok(None),
            }
        );
    }

    #[test]
    fn criar_com_conexao_caida_relê_o_nome_e_não_o_declara_nao_criado() {
        // a conexão caiu no CREATE: a tabela pode ter sido criada, então o nome é relido
        let criada = lida("clientes", &["id"]);
        let mut f = Falso { estado: Some(criada.clone()), cai_em: Some(0), ..Falso::default() };
        let d = aplicar(&mut f, None, "clientes", &sqls(1));
        assert_eq!(
            d,
            Desfecho::Parou {
                aplicadas: 0,
                mensagem: "conexão perdida".into(),
                cancelada: false,
                incerta: true,
                tabela: Ok(Some(criada)),
            }
        );
    }

    #[test]
    fn criar_nao_confere_base_e_relê_a_tabela_criada() {
        let criada = lida("clientes", &["id"]);
        let mut f = Falso { estado: None, passos: vec![criada.clone()], ..Falso::default() };
        let d = aplicar(&mut f, None, "clientes", &sqls(1));
        assert_eq!(d, Desfecho::Aplicada { tabela: Ok(Some(criada)) });
    }

    #[test]
    fn sem_conexao_para_conferir_nao_executa() {
        let base = lida("t", &["a"]);
        let mut f = Falso { estado: Some(base.clone()), ler_falha: true, ..Falso::default() };
        assert_eq!(aplicar(&mut f, Some(&base), "t", &sqls(1)), Desfecho::NaoConferiu("conexão perdida".into()));
        assert!(f.executadas.is_empty());
    }
}
