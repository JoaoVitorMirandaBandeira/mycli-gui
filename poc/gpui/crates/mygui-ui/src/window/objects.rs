//! Objetos do banco na lateral (#35): a definição (`SHOW CREATE`) numa aba nova, sem executar.
//! O texto vai para o editor como `editor_text` o monta; quem executa é o usuário. Se o objeto
//! mudou desde a última vez que foi visto, a aba abre com um bloco de comentários de diff antes
//! do DDL; ler, comparar e gravar a última definição acontece em segundo plano.
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};
use gpui_kit::{AppContext as _, Context, Entity, EntityId, Window};
use mygui_core::ddl_diff;
use mygui_db::definition_history;
use mygui_db::objects::{ObjectKind, editor_text};
use mygui_db::{ConnInfo, DbResult, Session};

use super::MainWindow;
use super::sidebar::Group;
use crate::connection::Connection;

/// Data e hora locais de `visto_em` (ms desde 1970), para o cabeçalho do diff.
fn data_hora_local(visto_em: u64) -> String {
    DateTime::<Utc>::from_timestamp_millis(i64::try_from(visto_em).unwrap_or(i64::MAX))
        .map(|dt| dt.with_timezone(&Local).format("%d/%m/%Y %H:%M:%S").to_string())
        .unwrap_or_else(|| "data desconhecida".into())
}

/// Definição recém-lida pronta para abrir na aba, com o registro para fazer depois que a aba abrir.
pub(super) struct DefinicaoParaAbrir {
    texto: String,
    registro: Option<RegistroDeDefinicao>,
}

/// Gravação da definição vista, deixada para depois que a aba abrir; leva o histórico já lido
/// para não ler o arquivo duas vezes no caminho comum.
struct RegistroDeDefinicao {
    caminho: PathBuf,
    historico: definition_history::Historico,
    kind: ObjectKind,
    chave: String,
    definicao: String,
    visto_em: u64,
}

impl RegistroDeDefinicao {
    fn gravar(self) {
        let _ = self.historico.registrar(&self.caminho, self.kind, &self.chave, &self.definicao, self.visto_em);
    }
}

/// Compara a definição recém-lida com a última guardada e monta o texto da aba (com o bloco de
/// comentários antes do DDL, se mudou). O registro da atual fica para depois que a aba abrir.
/// Definição com credencial (rotina/trigger/event/view ou tabela) abre sem bloco e não é guardada.
fn preparar_definicao(
    info: &ConnInfo,
    db: &str,
    kind: ObjectKind,
    name: &str,
    definicao: &str,
    historico: Option<&Path>,
) -> DefinicaoParaAbrir {
    let ddl = editor_text(kind, definicao);
    let Some(caminho) = historico else { return DefinicaoParaAbrir { texto: ddl, registro: None } };
    let lido = definition_history::carregar(caminho);
    let chave = definition_history::chave(info, db, kind, name);
    let bloco = if definition_history::proibida(kind, definicao) {
        None
    } else {
        lido.anterior(&chave).and_then(|anterior| {
            ddl_diff::bloco_comentario(&anterior.definicao, definicao, name, &data_hora_local(anterior.visto_em))
        })
    };
    let texto = match bloco {
        Some(bloco) => format!("{bloco}\n\n{ddl}"),
        None => ddl,
    };
    DefinicaoParaAbrir {
        texto,
        registro: Some(RegistroDeDefinicao {
            caminho: caminho.to_path_buf(),
            historico: lido,
            kind,
            chave,
            definicao: definicao.to_string(),
            visto_em: crate::window::history::now_ms(),
        }),
    }
}

/// `SHOW CREATE` do objeto, numa conexão própria, já no formato do editor e com o diff da
/// última definição vista, se mudou.
fn ler_definicao(
    info: &ConnInfo,
    db: &str,
    kind: ObjectKind,
    name: &str,
    historico: Option<&Path>,
) -> DbResult<DefinicaoParaAbrir> {
    let definicao = Session::connect(info)?.object_definition(db, kind, name)?;
    Ok(preparar_definicao(info, db, kind, name, &definicao, historico))
}

/// A definição lida ainda cabe na conexão atual? Não, se ela caiu, ou trocou de servidor ou de
/// banco desde o clique. Um ⟳ não conta: a conexão e o banco continuam os mesmos.
fn ainda_cabe(lida: &ConnInfo, db: &str, atual: &ConnInfo, db_atual: &str, desconectada: bool) -> bool {
    !desconectada && lida == atual && db == db_atual
}

/// Identifica uma leitura de definição: mesmo objeto na mesma conexão e banco não pede duas abas.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct DefinitionKey {
    conn: EntityId,
    db: String,
    kind: u8,
    name: String,
}

impl DefinitionKey {
    fn novo(conn: EntityId, db: &str, kind: ObjectKind, name: &str) -> Self {
        Self { conn, db: db.to_string(), kind: kind as u8, name: name.to_string() }
    }
}

impl MainWindow {
    /// Clique num objeto ou em "Ver DDL": lê a definição em segundo plano e, ao terminar, abre uma
    /// aba nova na mesma conexão e banco, com o texto no editor. Não executa nada. Pedidos
    /// diferentes correm em paralelo; o mesmo objeto em andamento não abre outra aba.
    pub(super) fn open_definition(
        &mut self,
        conn: &Entity<Connection>,
        kind: ObjectKind,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let historico: Option<PathBuf> = self.definition_history.clone();
        #[cfg(test)]
        let definicao_test = self.definition_for_test.clone();
        self.pedir_definicao(conn, kind, name, window, cx, move |info, db, kind, name| {
            #[cfg(test)]
            if let Some(definicao) = definicao_test {
                return Ok(preparar_definicao(info, db, kind, name, &definicao, historico.as_deref()));
            }
            ler_definicao(info, db, kind, name, historico.as_deref())
        });
    }

    /// Agenda a leitura de uma definição. Cada pedido fica guardado até terminar, quando sai da
    /// lista; fechar a janela descarta a lista e cancela as leituras que ainda estão em andamento.
    fn pedir_definicao<F>(
        &mut self,
        conn: &Entity<Connection>,
        kind: ObjectKind,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        ler: F,
    ) where
        F: FnOnce(&ConnInfo, &str, ObjectKind, &str) -> DbResult<DefinicaoParaAbrir> + Send + 'static,
    {
        let (info, db) = {
            let c = conn.read(cx);
            (c.info.clone(), c.schema.db.clone())
        };
        if db.is_empty() {
            let tab = self.active_tab().clone();
            tab.update(cx, |t, cx| t.toast("Escolha um banco para ver a definição", window, cx));
            return;
        }
        let chave = DefinitionKey::novo(conn.entity_id(), &db, kind, name);
        if self.definitions.contains_key(&chave) {
            return;
        }
        let tab = self.active_tab().clone();
        tab.update(cx, |t, cx| t.toast(format!("Lendo a definição de `{name}`…"), window, cx));
        let name = name.to_string();
        let (conn, read_db) = (conn.clone(), db.clone());
        let read_info = info.clone();
        let chave_da_leitura = chave.clone();
        let work = cx.background_spawn(async move { ler(&read_info, &db, kind, &name) });
        let task = cx.spawn_in(window, async move |this, cx| {
            let lido = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.definitions.remove(&chave_da_leitura);
                this.concluir_definicao(&conn, &info, &read_db, lido, window, cx);
            });
        });
        self.definitions.insert(chave, task);
    }

    /// Conclui a leitura de uma definição. Abre a aba na conexão do clique, se ela ainda é a mesma
    /// (`info` e `db` do clique), e só então grava a definição no histórico, em segundo plano. Se a
    /// leitura falhou, ou a conexão mudou, a aba ativa recebe o motivo como recado e nada abre
    /// nem é gravado.
    pub(super) fn concluir_definicao(
        &mut self,
        conn: &Entity<Connection>,
        info: &ConnInfo,
        db: &str,
        lido: DbResult<DefinicaoParaAbrir>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.active_tab().clone();
        let pronta = match lido {
            Ok(pronta) => pronta,
            Err(e) => {
                tab.update(cx, |t, cx| t.toast(format!("Não abriu a definição: {e}"), window, cx));
                return;
            }
        };
        let c = conn.read(cx);
        if !ainda_cabe(info, db, &c.info, &c.schema.db, c.is_disconnected()) {
            tab.update(cx, |t, cx| {
                t.toast("A conexão mudou enquanto a definição era lida. Clique de novo.", window, cx)
            });
            return;
        }
        _ = self.open_tab(&pronta.texto, conn.clone(), window, cx);
        if let Some(registro) = pronta.registro {
            cx.background_spawn(async move { registro.gravar() }).detach();
        }
    }

    /// Recolhe ou abre um grupo de objetos da lateral.
    pub(super) fn toggle_group(&mut self, group: Group, cx: &mut Context<Self>) {
        if !self.collapsed_groups.remove(&group) {
            self.collapsed_groups.insert(group);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{Bounds, TestAppContext, WindowBounds, WindowOptions, point, px, size};
    use mygui_db::{DbError, SavedConnection};

    use super::super::Home;
    use super::*;

    fn info(db: &str) -> ConnInfo {
        ConnInfo::from_url(&format!("mysql://test@127.0.0.1:1/{db}")).unwrap()
    }

    fn sem_historico(texto: impl Into<String>) -> DefinicaoParaAbrir {
        DefinicaoParaAbrir { texto: texto.into(), registro: None }
    }

    #[test]
    fn definicao_so_cabe_na_mesma_conexao_e_banco() {
        let a = info("app");
        let b = info("outro");
        assert!(ainda_cabe(&a, "app", &a, "app", false));
        // troca de banco ou de servidor no meio da leitura invalida a definição
        assert!(!ainda_cabe(&a, "app", &a, "outro", false));
        assert!(!ainda_cabe(&a, "app", &b, "app", false));
        assert!(!ainda_cabe(&a, "app", &a, "app", true));
    }

    /// A definição abre numa aba nova da conexão do clique, com o texto de `editor_text` e sem
    /// executar. Com a conexão mudada, ou com a leitura falhada, nada abre.
    #[gpui_kit::test]
    fn definicao_abre_na_conexao_do_clique_e_so_quando_ela_ainda_e_a_mesma(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let info_b = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_b").unwrap();
                let saved = vec![
                    SavedConnection { alias: "a".into(), info: info_a.clone() },
                    SavedConnection { alias: "b".into(), info: info_b },
                ];
                let home = Home { alias: Some("a".into()), info: info_a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                // a aba ativa passa a ser a de "b"; a aba 0 é a de "a", que recebe a definição
                win.choose_alias("b", window, cx);
                assert_eq!(win.tabs.itens().len(), 2);
                let conn_a = win.tabs.itens()[0].read(cx).connection().clone();
                conn_a.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_a".into());
                let info_a = (*conn_a.read(cx).info).clone();
                let texto = editor_text(ObjectKind::Table, "CREATE TABLE `t` (`id` int)");

                // leitura concluída com a conexão e o banco do clique: a aba nova está em "a"
                win.concluir_definicao(&conn_a, &info_a, "db_a", Ok(sem_historico(texto.clone())), window, cx);
                assert_eq!(win.tabs.itens().len(), 3);
                let nova = win.tabs.itens()[2].read(cx);
                assert_eq!(nova.connection().read(cx).alias.as_deref(), Some("a"));
                assert_eq!(nova.editor.read(cx).value(), texto.as_str());
                assert!(!nova.is_running());

                // banco trocado no meio da leitura: nada abre
                win.concluir_definicao(&conn_a, &info_a, "db_outro", Ok(sem_historico(texto.clone())), window, cx);
                assert_eq!(win.tabs.itens().len(), 3);

                // dados de conexão trocados no meio da leitura: nada abre
                let outra = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_c").unwrap();
                win.concluir_definicao(&conn_a, &outra, "db_a", Ok(sem_historico(texto)), window, cx);
                assert_eq!(win.tabs.itens().len(), 3);

                // leitura que falhou (ex.: sem permissão): só o recado, nenhuma aba
                let sem_permissao = DbError::Edit("Sem permissão para ver a definição da procedure p.".into());
                win.concluir_definicao(&conn_a, &info_a, "db_a", Err(sem_permissao), window, cx);
                assert_eq!(win.tabs.itens().len(), 3);
            });
        })
        .unwrap();
    }

    /// Cada leitura tem o próprio espaço: duas leituras de objetos diferentes terminam e abrem
    /// duas abas; o mesmo objeto pedido de novo enquanto lê abre uma só; a lista esvazia também
    /// quando a leitura falha.
    #[gpui_kit::test]
    fn definicoes_em_andamento_terminam_sem_duplicar_e_esvaziam_a_lista(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info_a.clone() }];
                let home = Home { alias: Some("a".into()), info: info_a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                conn.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_a".into());
                win.pedir_definicao(&conn, ObjectKind::Table, "t1", window, cx, |_, _, _, _| {
                    Ok(sem_historico("CREATE TABLE `t1` (`id` int)"))
                });
                win.pedir_definicao(&conn, ObjectKind::Procedure, "p1", window, cx, |_, _, _, _| {
                    Ok(sem_historico("CREATE PROCEDURE `p1`() SELECT 1"))
                });
                assert_eq!(win.definitions.len(), 2);
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                assert!(win.definitions.is_empty());
                assert_eq!(win.tabs.itens().len(), 3);
                let textos: Vec<String> =
                    win.tabs.itens().iter().skip(1).map(|t| t.read(cx).editor.read(cx).value().to_string()).collect();
                assert!(textos.iter().any(|t| t == "CREATE TABLE `t1` (`id` int)"));
                assert!(textos.iter().any(|t| t == "CREATE PROCEDURE `p1`() SELECT 1"));

                win.pedir_definicao(&conn, ObjectKind::Table, "t1", window, cx, |_, _, _, _| {
                    Ok(sem_historico("CREATE TABLE `t1` lida de novo"))
                });
                win.pedir_definicao(&conn, ObjectKind::Table, "t1", window, cx, |_, _, _, _| {
                    Ok(sem_historico("não deveria ler"))
                });
                assert_eq!(win.definitions.len(), 1);
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                assert!(win.definitions.is_empty());
                assert_eq!(win.tabs.itens().len(), 4);
                assert_eq!(win.tabs.itens()[3].read(cx).editor.read(cx).value(), "CREATE TABLE `t1` lida de novo");

                win.pedir_definicao(&conn, ObjectKind::Procedure, "p1", window, cx, |_, _, _, _| {
                    Err(DbError::Edit("Sem permissão para ver a definição da procedure p1.".into()))
                });
                assert_eq!(win.definitions.len(), 1);
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, _| {
                assert!(win.definitions.is_empty());
                assert_eq!(win.tabs.itens().len(), 4);
            });
        })
        .unwrap();
    }
    /// Abre a mesma definição duas vezes com uma mudança no meio: a primeira aba fica só com o
    /// DDL; a segunda ganha o bloco de comentários do diff antes do mesmo DDL, e nada é executado.
    #[gpui_kit::test]
    fn definicao_abre_duas_vezes_com_diff_e_sem_executar(cx: &mut TestAppContext) {
        let _dir = tempfile::tempdir().unwrap();
        let arquivo = _dir.path().join("ddl_seen.json");
        let old = "CREATE TABLE `t` (\n  `id` int NOT NULL,\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB AUTO_INCREMENT=1 DEFAULT CHARSET=utf8mb4";
        let new = "CREATE TABLE `t` (\n  `id` int NOT NULL,\n  `nome` varchar(20) DEFAULT NULL,\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB AUTO_INCREMENT=2 DEFAULT CHARSET=utf8mb4";
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info_a.clone() }];
                let home = Home { alias: Some("a".into()), info: info_a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                conn.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_a".into());

                let caminho = arquivo.clone();
                win.pedir_definicao(&conn, ObjectKind::Table, "t", window, cx, move |info, db, kind, name| {
                    Ok(preparar_definicao(info, db, kind, name, old, Some(&caminho)))
                });
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                assert_eq!(win.tabs.itens().len(), 2);
                let primeira = win.tabs.itens()[1].read(cx);
                assert_eq!(primeira.editor.read(cx).value(), editor_text(ObjectKind::Table, old));
                assert!(!primeira.is_running());
                assert!(win.hist.is_empty(), "abrir a definição não pode executar SQL");

                let caminho = arquivo.clone();
                win.pedir_definicao(&conn, ObjectKind::Table, "t", window, cx, move |info, db, kind, name| {
                    Ok(preparar_definicao(info, db, kind, name, new, Some(&caminho)))
                });
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, cx| {
                assert_eq!(win.tabs.itens().len(), 3);
                let segunda = win.tabs.itens()[2].read(cx);
                let texto = segunda.editor.read(cx).value().to_string();
                let esperado_ddl = editor_text(ObjectKind::Table, new);
                assert!(texto.starts_with("-- `t` mudou desde "), "{texto}");
                assert!(texto.contains(":\n-- +   `nome` varchar(20) DEFAULT NULL,\n\n"), "{texto}");
                assert!(!texto.contains("AUTO_INCREMENT=1"), "mudança só de AUTO_INCREMENT não entra no diff");
                assert!(!texto.contains("-- - "), "só a coluna nova mudou");
                assert!(texto.ends_with(&format!("\n\n{esperado_ddl}")), "{texto}");
                let bloco = texto.split("\n\n").next().unwrap();
                for linha in bloco.lines() {
                    assert!(linha.starts_with("-- "), "linha do bloco sem comentário: {linha:?}");
                }
                assert!(!segunda.is_running());
                assert!(win.hist.is_empty(), "abrir a definição não pode executar SQL");
            });
        })
        .unwrap();
    }

    /// Leitura que não cabe mais na conexão não grava no histórico; a próxima abertura, com a
    /// leitura anterior ainda guardada, mostra o bloco do diff.
    #[gpui_kit::test]
    fn leitura_que_nao_cabe_mais_nao_grava_e_a_proxima_abertura_mostra_o_bloco(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let arquivo = dir.path().join("ddl_seen.json");
        let old = "CREATE TABLE `t` (`id` int) ENGINE=InnoDB";
        let new = "CREATE TABLE `t` (`id` int, `nome` varchar(20)) ENGINE=InnoDB";
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info_a.clone() }];
                let home = Home { alias: Some("a".into()), info: info_a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        // primeira abertura: a definição é gravada depois que a aba abre, em segundo plano
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                win.definition_history = Some(arquivo.clone());
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                conn.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_a".into());
                let info_a = (*conn.read(cx).info).clone();
                let pronta = preparar_definicao(&info_a, "db_a", ObjectKind::Table, "t", old, Some(&arquivo));
                win.concluir_definicao(&conn, &info_a, "db_a", Ok(pronta), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
        let chave = definition_history::chave(&info_a, "db_a", ObjectKind::Table, "t");
        assert_eq!(definition_history::obter(&arquivo, &chave).unwrap().definicao, old);

        // banco trocado antes de concluir: a leitura nova não abre nem grava
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                let info_a = (*conn.read(cx).info).clone();
                let pronta = preparar_definicao(&info_a, "db_a", ObjectKind::Table, "t", new, Some(&arquivo));
                conn.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_outro".into());
                let abas = win.tabs.itens().len();
                win.concluir_definicao(&conn, &info_a, "db_a", Ok(pronta), window, cx);
                assert_eq!(win.tabs.itens().len(), abas);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            definition_history::obter(&arquivo, &chave).unwrap().definicao,
            old,
            "leitura que não cabe não pode gravar"
        );

        // de volta ao banco: a próxima abertura compara com a leitura antiga e mostra o bloco
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                conn.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_a".into());
                let info_a = (*conn.read(cx).info).clone();
                let pronta = preparar_definicao(&info_a, "db_a", ObjectKind::Table, "t", new, Some(&arquivo));
                win.concluir_definicao(&conn, &info_a, "db_a", Ok(pronta), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, cx| {
                assert_eq!(win.tabs.itens().len(), 3);
                let texto = win.tabs.itens()[2].read(cx).editor.read(cx).value().to_string();
                assert!(texto.starts_with("-- `t` mudou desde "), "{texto}");
                assert!(texto.contains("-- - CREATE TABLE `t` (`id` int) ENGINE=InnoDB"), "{texto}");
                assert!(
                    texto.contains("-- + CREATE TABLE `t` (`id` int, `nome` varchar(20)) ENGINE=InnoDB"),
                    "{texto}"
                );
                assert!(texto.ends_with(&format!("\n\n{}", editor_text(ObjectKind::Table, new))), "{texto}");
            });
        })
        .unwrap();
    }

    /// View com credencial abre só com o DDL, sem bloco, e tira a entrada antiga do histórico.
    #[gpui_kit::test]
    fn view_com_credencial_abre_sem_bloco_e_sai_do_historico(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let arquivo = dir.path().join("ddl_seen.json");
        let comum = "CREATE VIEW `v` AS SELECT 1 AS x";
        let sensivel = "CREATE VIEW `v` AS SELECT PASSWORD('SENHA-SINTETICA-35') AS x";
        let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
        let chave = definition_history::chave(&info_a, "db_a", ObjectKind::View, "v");
        definition_history::registrar(&arquivo, ObjectKind::View, &chave, comum, 1).unwrap();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let saved = vec![SavedConnection { alias: "a".into(), info: info_a.clone() }];
                let home = Home { alias: Some("a".into()), info: info_a.clone() };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                conn.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_a".into());
                let pronta = preparar_definicao(&info_a, "db_a", ObjectKind::View, "v", sensivel, Some(&arquivo));
                assert_eq!(pronta.texto, editor_text(ObjectKind::View, sensivel), "credencial abre sem bloco");
                win.concluir_definicao(&conn, &info_a, "db_a", Ok(pronta), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, cx| {
                assert_eq!(win.tabs.itens().len(), 2);
                assert_eq!(
                    win.tabs.itens()[1].read(cx).editor.read(cx).value(),
                    editor_text(ObjectKind::View, sensivel)
                );
            });
        })
        .unwrap();
        assert_eq!(definition_history::obter(&arquivo, &chave), None, "a entrada anterior também sai");
    }

    /// Passa pelo `open_definition` de verdade, com `self.definition_history` ligado: a definição
    /// devolvida pelo teste abre a aba, é gravada depois e a abertura seguinte mostra o diff.
    #[gpui_kit::test]
    fn open_definition_usa_definition_history_e_grava_depois_de_abrir(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let arquivo = dir.path().join("ddl_seen.json");
        let old = "CREATE TABLE `t` (`id` int) ENGINE=InnoDB";
        let new = "CREATE TABLE `t` (`id` int, `nome` varchar(20)) ENGINE=InnoDB";
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info_a.clone() }];
                let home = Home { alias: Some("a".into()), info: info_a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                win.definition_history = Some(arquivo.clone());
                win.definition_for_test = Some(old.to_string());
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                conn.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_a".into());
                win.open_definition(&conn, ObjectKind::Table, "t", window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
        let chave = definition_history::chave(&info_a, "db_a", ObjectKind::Table, "t");
        assert_eq!(definition_history::obter(&arquivo, &chave).unwrap().definicao, old);

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                assert_eq!(win.tabs.itens().len(), 2);
                assert_eq!(win.tabs.itens()[1].read(cx).editor.read(cx).value(), editor_text(ObjectKind::Table, old));
                win.definition_for_test = Some(new.to_string());
                let conn = win.tabs.itens()[0].read(cx).connection().clone();
                win.open_definition(&conn, ObjectKind::Table, "t", window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, cx| {
                assert_eq!(win.tabs.itens().len(), 3);
                let texto = win.tabs.itens()[2].read(cx).editor.read(cx).value().to_string();
                assert!(texto.starts_with("-- `t` mudou desde "), "{texto}");
                assert!(texto.ends_with(&format!("\n\n{}", editor_text(ObjectKind::Table, new))), "{texto}");
            });
        })
        .unwrap();
        assert_eq!(definition_history::obter(&arquivo, &chave).unwrap().definicao, new);
    }
}
