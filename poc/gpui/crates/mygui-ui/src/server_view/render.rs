//! A tela do painel do servidor: cabeçalho com pausa e fechar, as seções à vista e a confirmação do
//! `KILL`. As regras (filtro, ordem, alvo, histórico, árvore) estão em `regras`.
use std::ops::Range;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Editor, EditorState, Input};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement,
    Render, StatefulInteractiveElement as _, Styled, Window, div, px, uniform_list,
};
use mygui_core::deadlock::{Deadlock, Transacao, le_deadlock};
use mygui_db::server_panel::{Processo, Replica, TopConsulta, kill_sql};

use super::regras::{self, Alvo, PONTOS, SQL_VISTO, alturas, corta_sql, e_deste_painel, e_longo, texto_ciclo, valor};
use super::{DeadlockVista, Secao, ServerView};
use crate::theme::Palette;
use crate::widgets::{button, segmented};

/// Caracteres do SQL na linha da tabela (o resto aparece na confirmação, até `SQL_VISTO`).
const SQL_NA_LINHA: usize = 120;
/// Caracteres do SQL de cada transação no cartão do deadlock (o texto original tem o inteiro).
const SQL_CARTAO: usize = 200;
/// Altura de cada linha de processo (pixels), fixa para a lista virtual.
const LINHA_PROCESSO: f32 = 34.;
/// Altura máxima de cada sparkline da pulsação, em pixels.
const ALTURA_SPARKLINE: f32 = 28.;

impl Render for ServerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // a janela desenhou: a próxima leitura pode sair (janela oculta não chega aqui)
        self.desenhou = true;
        self.atualiza_vista_do_deadlock(window, cx);
        let p = Palette::of(cx);
        let view = cx.entity();
        let rotulo = self.rotulo_conexao(cx);
        let pausado = self.pausado;
        let caiu = match &self.estado {
            super::Estado::Caiu(motivo) => Some(motivo.clone()),
            super::Estado::Pronto => None,
        };
        let estado = match (&caiu, pausado) {
            (Some(_), _) => "conexão perdida".to_string(),
            (None, true) => "pausado".to_string(),
            (None, false) => "atualiza a cada 2 s".to_string(),
        };

        let cabeca =
            div()
                .flex()
                .items_center()
                .gap_2()
                .px(px(14.))
                .py(px(8.))
                .border_b_1()
                .border_color(p.line)
                .child(div().font_weight(FontWeight::BOLD).child(format!("Painel do servidor · {rotulo}")))
                .child(div().text_size(px(12.)).text_color(p.mut_).child(estado))
                .child(div().flex_1())
                .child(
                    button("server-pausa", &p)
                        .on_click(cx.listener(|v, _, _, cx| v.alterna_pausa(cx)))
                        .child(if pausado { "▶ Retomar" } else { "⏸ Pausar" }),
                )
                .child(
                    button("server-fechar", &p)
                        .on_click(cx.listener(|v, _, window, cx| v.fecha(window, cx)))
                        .child("Fechar (Esc)"),
                );

        let secoes =
            segmented("server-secoes", &Secao::TODAS.map(|s| (s, s.rotulo())), self.secao, &p, move |s, _, cx| {
                view.update(cx, |v, cx| v.muda_secao(s, cx))
            });

        let mut corpo = div().flex().flex_col().flex_1().min_h_0().gap_2().px(px(14.)).py(px(10.));
        if let Some(motivo) = &caiu {
            corpo = corpo.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(p.bg2)
                    .text_color(p.err)
                    .child(format!("Não foi possível falar com o servidor: {motivo}"))
                    .child(
                        button("server-retry", &p)
                            .on_click(cx.listener(|v, _, _, cx| v.tenta_de_novo(cx)))
                            .child("Tentar de novo"),
                    ),
            );
        }
        if let Some(aviso) = self.aviso.clone() {
            corpo = corpo.child(div().text_color(p.warn).child(aviso));
        }
        corpo = corpo.child(match self.secao {
            Secao::Processos => self.corpo_processos(&p, cx).into_any_element(),
            Secao::Bloqueios => div()
                .id("server-bloqueios")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(self.corpo_bloqueios(&p, cx))
                .into_any_element(),
            Secao::Pulsacao => self.corpo_pulsacao(&p).into_any_element(),
            Secao::Top => self.corpo_top(&p, cx).into_any_element(),
            Secao::Variaveis => self.corpo_variaveis(&p, cx).into_any_element(),
        });

        div()
            .key_context("ServerPanel")
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &super::FecharPainel, window, cx| v.fecha(window, cx)))
            // a camada cobre a janela e não deixa o clique passar para o que está embaixo
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .right_0()
            .occlude()
            .flex()
            .flex_col()
            .bg(p.bg)
            .text_color(p.fg)
            .font_family(Palette::ui(cx))
            .text_size(px(13.))
            .child(cabeca)
            .child(div().flex().px(px(14.)).py(px(8.)).child(secoes))
            .child(corpo)
    }
}

impl ServerView {
    /// A vista do último deadlock (a leitura em cartões e o editor do texto original) só é refeita quando o
    /// texto muda: senão a seleção se perde a cada tique, e a leitura roda de novo sem motivo.
    fn atualiza_vista_do_deadlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let texto = match &self.deadlock {
            Some(Ok(Some(t))) if !t.is_empty() => t,
            _ => {
                self.deadlock_vista = None;
                return;
            }
        };
        if self.deadlock_vista.as_ref().is_some_and(|v| v.texto == *texto) {
            return;
        }
        let editor = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true).default_value(texto.clone()));
        editor.update(cx, |e, cx| e.set_readonly(true, cx));
        let leitura = le_deadlock(texto);
        let donos = leitura.as_ref().map(|l| l.transacoes.iter().map(|t| l.quem_segura(t.numero)).collect());
        self.deadlock_vista =
            Some(DeadlockVista { texto: texto.clone(), donos: donos.unwrap_or_default(), leitura, editor });
    }

    fn corpo_processos(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let somente = self.somente_leitura(cx);
        let filtro = self.filtro_processos.read(cx).value().to_string();
        let mut corpo = div().flex().flex_col().flex_1().min_h_0().gap_2();
        if somente {
            corpo = corpo.child(
                div()
                    .text_color(p.warn)
                    .child("Conexão somente leitura: encerrar processo está desligado nesta conexão."),
            );
        }
        corpo =
            corpo.child(div().debug_selector(|| "filtro-processos".into()).child(Input::new(&self.filtro_processos)));
        let lista = match &self.processos {
            None => return corpo.child(div().text_color(p.mut_).child("Carregando…")),
            Some(Err(motivo)) => return corpo.child(div().text_color(p.err).child(motivo.clone())),
            Some(Ok(lista)) => lista,
        };
        // só as posições que casam com o filtro: os processos ficam em `self.processos`, sem copiar a cada desenho
        let ordem = regras::ordem_processos(lista, &filtro);
        corpo = corpo.child(div().text_size(px(12.)).text_color(p.mut_).child(format!(
            "{} de {} processo(s) · ativos primeiro, por tempo",
            ordem.len(),
            lista.len()
        )));
        let total = ordem.len();
        // lista virtual: só as linhas à vista são montadas
        let tabela = uniform_list(
            "server-processos",
            total,
            cx.processor(move |this, range: Range<usize>, _, cx| -> Vec<AnyElement> {
                let p = Palette::of(cx);
                // a ordem foi feita com esta lista: a leitura nova chega com novo desenho, então os índices batem
                let Some(Ok(lista)) = &this.processos else { return vec![] };
                range
                    .filter_map(|i| ordem.get(i).and_then(|&j| lista.get(j)))
                    .map(|proc| this.linha_processo(proc, somente, &p, cx).into_any_element())
                    .collect()
            }),
        )
        .w_full()
        .flex_1();
        corpo.child(tabela)
    }

    fn linha_processo(&self, proc: &Processo, somente: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        let proprio = e_deste_painel(proc, self.proprio);
        let longo = e_longo(proc);
        let bloqueado = somente || proprio;
        let motivo = if proprio {
            "este painel"
        } else if somente {
            "somente leitura"
        } else {
            ""
        };
        let sql = proc.sql.as_deref().map(|s| corta_sql(s, SQL_NA_LINHA)).unwrap_or_default();
        let snap = proc.clone();
        let snap_q = proc.clone();
        let mut acoes = div().flex().items_center().gap_1().flex_none();
        if !motivo.is_empty() {
            acoes = acoes.child(div().text_size(px(11.)).text_color(p.mut_).child(motivo));
        }
        acoes = acoes
            .child(if bloqueado {
                button(("kill-off", proc.id as usize), p).opacity(0.5).child("KILL").into_any_element()
            } else {
                button(("kill", proc.id as usize), p)
                    .text_color(p.err)
                    .on_click(cx.listener(move |v, _, window, cx| v.pede_kill(&snap, false, window, cx)))
                    .child("KILL")
                    .into_any_element()
            })
            .child(if bloqueado {
                button(("killq-off", proc.id as usize), p).opacity(0.5).child("KILL QUERY").into_any_element()
            } else {
                button(("killq", proc.id as usize), p)
                    .on_click(cx.listener(move |v, _, window, cx| v.pede_kill(&snap_q, true, window, cx)))
                    .child("KILL QUERY")
                    .into_any_element()
            });
        div()
            .flex()
            .items_center()
            .gap_3()
            .w_full()
            .px(px(8.))
            // altura fixa: a lista virtual precisa de linhas do mesmo tamanho
            .h(px(LINHA_PROCESSO))
            .border_b_1()
            .border_color(p.line)
            .when(longo, |d| d.bg(p.warn.opacity(0.14)))
            .child(div().w(px(56.)).flex_none().font_family(Palette::mono(cx)).child(proc.id.to_string()))
            .child(div().w(px(150.)).flex_none().truncate().child(format!("{}@{}", proc.usuario, proc.host)))
            .child(
                div()
                    .w(px(64.))
                    .flex_none()
                    .font_weight(if longo { FontWeight::BOLD } else { FontWeight::NORMAL })
                    .text_color(if longo { p.warn } else { p.fg })
                    .child(format!("{} s", proc.tempo_s)),
            )
            .child(div().w(px(90.)).flex_none().truncate().child(proc.comando.clone()))
            .child(div().flex_1().min_w_0().truncate().font_family(Palette::mono(cx)).child(sql))
            .child(acoes)
    }

    fn corpo_bloqueios(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mut corpo = div().flex().flex_col().gap_2();
        match &self.bloqueios {
            None => corpo = corpo.child(div().text_color(p.mut_).child("Carregando…")),
            Some(Err(motivo)) => corpo = corpo.child(div().text_color(p.err).child(motivo.clone())),
            Some(Ok(b)) if b.lista.is_empty() => {
                corpo = corpo.child(div().text_color(p.mut_).child("Nenhum bloqueio agora."));
            }
            Some(Ok(b)) => {
                if b.cadeias.truncado {
                    corpo = corpo.child(
                        div()
                            .text_color(p.warn)
                            .child("O grafo de esperas é grande demais: a lista abaixo pode estar incompleta."),
                    );
                }
                for ciclo in &b.cadeias.ciclos {
                    corpo = corpo.child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.err)
                            .child(format!("Ciclo de espera: {}", texto_ciclo(ciclo))),
                    );
                }
                let mut arvore = div().font_family(Palette::mono(cx)).text_size(px(12.5));
                for linha in &b.linhas {
                    let cor = if linha.em_ciclo { p.err } else { p.fg };
                    arvore = arvore.child(div().text_color(cor).whitespace_nowrap().child(linha.texto.clone()));
                }
                if b.linhas.len() >= regras::LINHAS_ARVORE {
                    corpo = corpo.child(div().text_color(p.warn).child("Árvore cortada no limite de linhas."));
                }
                corpo = corpo.child(div().text_size(px(12.)).text_color(p.mut_).child(
                    "Quem trava quem: cada processo aparece sob o que ele bloqueia; o nome da tabela vem no bloqueio.",
                ));
                corpo = corpo.child(arvore);
            }
        }
        corpo = corpo.child(div().mt(px(8.)).font_weight(FontWeight::SEMIBOLD).child("Último deadlock"));
        match &self.deadlock {
            None => corpo.child(div().text_color(p.mut_).child("Carregando…")),
            Some(Err(motivo)) => corpo.child(div().text_color(p.err).child(motivo.clone())),
            Some(Ok(None)) => corpo.child(div().text_color(p.mut_).child("Nenhum deadlock registrado.")),
            Some(Ok(Some(_))) => match &self.deadlock_vista {
                Some(vista) => match &vista.leitura {
                    Some(leitura) => corpo.child(self.corpo_deadlock(leitura, &vista.donos, p, cx)),
                    // o texto não se entende: mostra como ele veio, como antes dos cartões
                    None => corpo.child(editor_do_deadlock(vista)),
                },
                None => corpo,
            },
        }
    }

    /// O último deadlock em cartões: uma transação por cartão, a desfeita marcada, e a espera ligada à
    /// transação que segura a trava (com seta). Espera sem dono conhecido fica dentro do cartão, sem dizer
    /// de quem. O texto original fica recolhido embaixo. `donos` vem da leitura (um por transação, já calculado).
    fn corpo_deadlock(&self, leitura: &Deadlock, donos: &[Option<u32>], p: &Palette, cx: &mut Context<Self>) -> Div {
        let mut corpo = div().flex().flex_col().gap_2();
        if let Some(quando) = &leitura.quando {
            corpo = corpo.child(div().text_size(px(12.)).text_color(p.mut_).child(format!("Quando: {quando}")));
        }
        for (i, t) in leitura.transacoes.iter().enumerate() {
            let dono = donos.get(i).copied().flatten();
            let espera_solta = t.espera.as_ref().filter(|_| dono.is_none()).map(regras::texto_trava);
            corpo = corpo.child(cartao_transacao(t, leitura.desfeita == Some(t.numero), espera_solta, p, cx));
            if let (Some(espera), Some(dono)) = (&t.espera, dono) {
                // a seta aponta para o cartão de quem segura: para baixo se vem depois, para cima se vem antes
                let seta = match leitura.transacoes.iter().position(|x| x.numero == dono) {
                    Some(j) if j > i => "↓",
                    _ => "↑",
                };
                let numero = t.numero;
                corpo = corpo.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl(px(18.))
                        .child(div().font_weight(FontWeight::BOLD).text_color(p.acc).child(seta))
                        // o texto quebra dentro da linha: a ligação não empurra a largura da tela
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(move || format!("deadlock-ligacao-{numero}"))
                                .child(regras::texto_ligacao(espera, dono)),
                        ),
                );
            }
        }
        if leitura.desfeita.is_none() {
            corpo = corpo.child(
                div().text_size(px(12.)).text_color(p.warn).child("O texto não diz qual transação o servidor desfez."),
            );
        }
        let aberto = self.deadlock_original_aberto;
        corpo = corpo.child(
            button("deadlock-original", p)
                .debug_selector(|| "deadlock-original-botao".into())
                .on_click(cx.listener(|v, _, _, cx| {
                    v.deadlock_original_aberto = !v.deadlock_original_aberto;
                    cx.notify();
                }))
                .child(if aberto { "▾ Ocultar texto original" } else { "▸ Ver texto original" }),
        );
        if let Some(vista) = self.deadlock_vista.as_ref().filter(|_| aberto) {
            corpo = corpo.child(editor_do_deadlock(vista));
        }
        corpo
    }

    fn corpo_pulsacao(&self, p: &Palette) -> Div {
        let mut corpo = div().flex().flex_col().gap_3();
        let pulso = match &self.pulso {
            None => return corpo.child(div().text_color(p.mut_).child("Carregando…")),
            Some(Err(motivo)) => return corpo.child(div().text_color(p.err).child(motivo.clone())),
            Some(Ok(pulso)) => pulso,
        };
        if pulso.reiniciou {
            corpo = corpo.child(div().text_color(p.warn).child("O servidor reiniciou: as taxas recomeçam."));
        }
        let replica = match &self.replicas {
            None => "Carregando…".to_string(),
            Some(Err(motivo)) => motivo.clone(),
            Some(Ok(lista)) => texto_replicas(lista),
        };
        let t = &self.tendencias;
        corpo.child(
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .child(metrica("Consultas/s", pulso_valor(pulso.qps), Some(t.qps.pontos()), p))
                .child(metrica("Conexões/s", pulso_valor(pulso.conexoes_por_s), Some(t.conexoes.pontos()), p))
                .child(metrica("Threads conectadas", valor(pulso.threads_conectadas), None, p))
                .child(metrica("Threads ativas", valor(pulso.threads_ativas), Some(t.ativas.pontos()), p))
                .child(metrica(
                    "Acerto do buffer pool",
                    pulso_pct(pulso.acerto_buffer_pool),
                    Some(t.acerto.pontos()),
                    p,
                ))
                .child(metrica("Atraso da réplica", replica, Some(t.atraso.pontos()), p)),
        )
    }

    fn corpo_top(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mut corpo = div().flex().flex_col().flex_1().min_h_0().gap_2();
        let lista = match &self.top {
            None => return corpo.child(div().text_color(p.mut_).child("Carregando…")),
            Some(Err(motivo)) => return corpo.child(div().text_color(p.err).child(motivo.clone())),
            Some(Ok(lista)) => lista,
        };
        if let Some(aviso) = &lista.aviso {
            corpo = corpo.child(div().text_color(p.warn).child(aviso.clone()));
        }
        let lista = &lista.consultas;
        if lista.is_empty() {
            return corpo.child(div().text_color(p.mut_).child("Nenhuma consulta registrada ainda."));
        }
        corpo =
            corpo.child(div().text_size(px(12.)).text_color(p.mut_).child(
                "Ordem pelo tempo total. “Abrir no editor” cria uma aba com o texto normalizado, sem executar.",
            ));
        corpo = corpo.child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px(px(8.))
                .text_size(px(11.5))
                .text_color(p.mut_)
                .child(div().flex_1().child("Consulta (normalizada)"))
                .child(div().w(px(110.)).flex_none().child("Banco"))
                .child(div().w(px(70.)).flex_none().child("Execuções"))
                .child(div().w(px(90.)).flex_none().child("Total"))
                .child(div().w(px(90.)).flex_none().child("Média"))
                .child(div().w(px(100.)).flex_none().child("Linhas lidas"))
                .child(div().w(px(120.)).flex_none()),
        );
        let mut tabela = div().id("server-top").flex_1().min_h_0().overflow_y_scroll();
        for (i, t) in lista.iter().enumerate() {
            tabela = tabela.child(self.linha_top(i, t, p, cx));
        }
        corpo.child(tabela)
    }

    fn linha_top(&self, i: usize, t: &TopConsulta, p: &Palette, cx: &mut Context<Self>) -> Div {
        let digest = t.digest.clone();
        div()
            .flex()
            .items_center()
            .gap_3()
            .px(px(8.))
            .py(px(4.))
            .border_b_1()
            .border_color(p.line)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(Palette::mono(cx))
                    .child(corta_sql(&t.digest, SQL_NA_LINHA)),
            )
            .child(
                div().w(px(110.)).flex_none().truncate().text_color(p.mut_).child(t.banco.clone().unwrap_or_default()),
            )
            .child(div().w(px(70.)).flex_none().child(format!("{} ×", t.execucoes)))
            .child(div().w(px(90.)).flex_none().child(format!("{:.1} ms", t.total_ms)))
            .child(div().w(px(90.)).flex_none().child(format!("{:.2} ms", t.media_ms)))
            .child(div().w(px(100.)).flex_none().child(format!("{} lin.", t.linhas_examinadas)))
            .child(
                button(("top-editor", i), p)
                    .on_click(cx.listener(move |v, _, window, cx| v.abre_no_editor(&digest, window, cx)))
                    .child("Abrir no editor"),
            )
    }

    fn corpo_variaveis(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let filtro = self.filtro_variaveis.read(cx).value().to_string();
        let mut corpo = div().flex().flex_col().flex_1().min_h_0().gap_2();
        corpo = corpo.child(
            div().flex().items_center().gap_2().child(div().flex_1().child(Input::new(&self.filtro_variaveis))).child(
                button("server-reler", p).on_click(cx.listener(|v, _, _, cx| v.recarrega_variaveis(cx))).child("Reler"),
            ),
        );
        // cada conjunto mostra o próprio estado: um erro em um não esconde o outro
        let mut linhas: Vec<(&'static str, String, String)> = vec![];
        for (titulo, dados) in [("variáveis", &self.variaveis), ("status", &self.status)] {
            match dados {
                None => corpo = corpo.child(div().text_color(p.mut_).child(format!("{titulo}: carregando…"))),
                Some(Err(motivo)) => {
                    corpo = corpo.child(div().text_color(p.err).child(format!("{titulo}: {motivo}")));
                }
                Some(Ok(pares)) => {
                    for (nome, valor) in regras::filtra_pares(pares, &filtro) {
                        linhas.push((titulo, nome.to_string(), valor.to_string()));
                    }
                }
            }
        }
        let total = linhas.len();
        corpo = corpo.child(div().text_size(px(12.)).text_color(p.mut_).child(format!("{total} linha(s)")));
        let mono = Palette::mono(cx);
        let (fg, mut_) = (p.fg, p.mut_);
        let lista = uniform_list(
            "server-vars",
            total,
            cx.processor(move |_, range: Range<usize>, _, _| -> Vec<AnyElement> {
                range
                    .map(|i| {
                        let (tipo, nome, valor) = &linhas[i];
                        div()
                            .flex()
                            .gap_3()
                            .w_full()
                            .px(px(8.))
                            .h(px(22.))
                            .items_center()
                            .child(div().w(px(70.)).flex_none().text_size(px(11.)).text_color(mut_).child(*tipo))
                            .child(
                                div().w(px(300.)).flex_none().truncate().font_family(mono.clone()).child(nome.clone()),
                            )
                            .child(div().flex_1().min_w_0().truncate().text_color(fg).child(valor.clone()))
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .w_full()
        .flex_1();
        corpo.child(lista)
    }

    /// "Quero encerrar este processo": abre a confirmação com o id, o dono, o SQL e o comando exato.
    /// Nada é executado aqui; o `KILL` só sai pelo botão do diálogo.
    pub(super) fn pede_kill(
        &mut self,
        proc: &Processo,
        so_consulta: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let alvo = Alvo::de(proc);
        let comando = kill_sql(proc.id, so_consulta);
        let sql = corta_sql(proc.sql.as_deref().unwrap_or("(sem instrução em curso)"), SQL_VISTO);
        let quem = format!("{}@{}", proc.usuario, proc.host);
        let banco = proc.banco.clone().unwrap_or_else(|| "—".into());
        let conexao = self.rotulo_conexao(cx);
        let producao = self.e_producao(cx);
        let view = cx.entity();
        let titulo = if so_consulta { "Cancelar a consulta em curso?" } else { "Encerrar o processo?" };
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (view, alvo) = (view.clone(), alvo.clone());
            let comando_go = comando.clone();
            dialog
                .title(titulo)
                .w(px(560.))
                // Enter não confirma: só o clique, como nos comandos perigosos do editor
                .on_ok(|_, _, _| false)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .children(producao.then(|| {
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.err)
                                .child("CONEXÃO DE PRODUÇÃO: o comando vai para o servidor de produção.")
                        }))
                        .child(div().child(format!("Processo {} · {quem}", alvo.id)))
                        .child(div().text_color(p.mut_).child(format!("Conexão: {conexao} · banco: {banco}")))
                        .child(
                            div()
                                .max_h(px(160.))
                                .overflow_hidden()
                                .px(px(10.))
                                .py(px(8.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(p.line)
                                .bg(p.bg2)
                                .font_family(Palette::mono(cx))
                                .text_size(px(12.5))
                                .child(sql.clone()),
                        )
                        .child(
                            div()
                                .font_family(Palette::mono(cx))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Comando: {comando}")),
                        )
                        .child(div().text_size(px(12.)).text_color(p.mut_).child(
                            "Antes de executar, o servidor é consultado de novo. Se o id já não for este processo, nada é encerrado.",
                        )),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            button("server-kill-cancel", &p)
                                .child("Cancelar")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            button("server-kill-run", &p)
                                .bg(p.err)
                                .border_color(p.err)
                                .text_color(p.bg)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Executar {comando_go}"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let alvo = alvo.clone();
                                    view.update(cx, |v, cx| v.executa_kill(alvo, so_consulta, cx));
                                }),
                        ),
                )
        });
    }
}

/// Um valor da pulsação: `—` quando não há taxa (primeira leitura, intervalo zero, sem leitura).
fn pulso_valor(v: Option<f64>) -> String {
    valor(v.map(|x| format!("{x:.1}")))
}

fn pulso_pct(v: Option<f64>) -> String {
    valor(v.map(|x| format!("{x:.1} %")))
}

/// Atraso de cada canal de replicação. Sem canal, o servidor não replica.
fn texto_replicas(lista: &[Replica]) -> String {
    if lista.is_empty() {
        return "sem réplica".into();
    }
    lista
        .iter()
        .map(|r| {
            let canal = if r.canal.is_empty() { "principal".to_string() } else { r.canal.clone() };
            let atraso = valor(r.atraso_s.map(|s| format!("{s} s")));
            format!("{canal}: {atraso} (IO {}, SQL {})", r.io_rodando, r.sql_rodando)
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Um cartão de transação do deadlock: número, thread e tempo ativo; o SQL numa linha, cortado; o que
/// segura; e a espera que não tem dono conhecido (a que tem dono sai como ligação, abaixo do cartão).
/// Desfeita fica em palavras e em vermelho.
fn cartao_transacao(t: &Transacao, desfeita: bool, espera_solta: Option<String>, p: &Palette, cx: &App) -> Div {
    let mut cabeca = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("Transação ({})", t.numero)));
    if desfeita {
        cabeca = cabeca.child(
            div().font_weight(FontWeight::BOLD).text_color(p.err).child("DESFEITA: o servidor desfez esta transação"),
        );
    }
    let mut dados = vec![];
    if let Some(thread) = t.thread {
        dados.push(format!("thread {thread}"));
    }
    if let Some(ativa) = t.ativa_s {
        dados.push(format!("ativa há {ativa} s"));
    }
    let sql = match &t.sql {
        Some(sql) => regras::sql_numa_linha(sql, SQL_CARTAO),
        None => "(o SQL não aparece no texto)".to_string(),
    };
    // sem trava segurada no texto, não se afirma que não segura nada: só que o texto não diz
    let segura = if t.segura.is_empty() {
        "o texto não diz".to_string()
    } else {
        t.segura.iter().map(regras::texto_trava).collect::<Vec<_>>().join(" · ")
    };
    let numero = t.numero;
    let mut cartao = div()
        .flex()
        .flex_col()
        .gap_1()
        .p(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(if desfeita { p.err } else { p.line })
        .bg(p.bg2)
        .debug_selector(move || format!("deadlock-cartao-{numero}"))
        .child(cabeca)
        .child(div().text_size(px(12.)).text_color(p.mut_).child(dados.join(" · ")))
        // uma linha só: o SQL longo corta com reticências (o texto original mostra o inteiro)
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(Palette::mono(cx))
                .debug_selector(move || format!("deadlock-sql-{numero}"))
                .child(sql),
        )
        .child(div().text_size(px(12.)).child(format!("Segura: {segura}")));
    if let Some(espera) = espera_solta {
        cartao = cartao.child(div().text_size(px(12.)).child(format!("Espera: {espera}")));
    }
    cartao
}

/// O texto original do deadlock: só leitura e selecionável, como o texto veio do servidor.
fn editor_do_deadlock(vista: &DeadlockVista) -> Div {
    div()
        .debug_selector(|| "deadlock-original-texto".into())
        .h(px(220.))
        .child(Editor::new(&vista.editor).h_full().bordered(false))
}

/// Um valor da pulsação com a sparkline das últimas leituras (quando a métrica tem histórico).
fn metrica(rotulo: &str, valor: String, pontos: Option<Vec<Option<f64>>>, p: &Palette) -> Div {
    let mut tile = div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w(px(170.))
        .p(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(p.line)
        .bg(p.bg2)
        .child(div().text_size(px(11.5)).text_color(p.mut_).child(rotulo.to_string()))
        .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child(valor));
    if let Some(pontos) = pontos {
        tile = tile.child(sparkline(&pontos, p));
    }
    tile
}

/// A sparkline de uma métrica: uma barra por leitura, lacuna sem barra. Barras do próprio GPUI, sem biblioteca.
fn sparkline(pontos: &[Option<f64>], p: &Palette) -> Div {
    // largura fixa (PONTOS barras de 4 px com 2 px de espaço): o cartão não muda de tamanho enquanto o histórico cresce
    let mut barras =
        div().flex().items_end().justify_end().gap(px(2.)).h(px(ALTURA_SPARKLINE)).w(px(PONTOS as f32 * 6.));
    for altura in alturas(pontos) {
        let barra = match altura {
            Some(a) => div().w(px(4.)).h(px((a * ALTURA_SPARKLINE).max(1.))).bg(p.acc),
            None => div().w(px(4.)),
        };
        barras = barras.child(barra);
    }
    barras
}
