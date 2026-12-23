//! Comparar o resultado desta aba com o de outra aba (#37): escolhe a outra aba e a coluna de chave e
//! vê as linhas novas, removidas, alteradas e as células que mudaram. Nada é executado: compara o que
//! já está na tela das duas abas, como estava ao abrir. A leitura e a comparação rodam em segundo
//! plano; fechar o diálogo descarta o que faltava.
mod lista;
mod regras;

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Task,
    TestSupportExt as _, WeakEntity, Window, actions, div, px,
};
use mygui_core::history::age_label;
use mygui_core::result_diff::{Diferenca, LIMITE_TEXTO, Resultado, comparar};
use mygui_db::{ResultSet, Row};

use crate::grid::paging::ChartPages;
use crate::tab::Tab;
use crate::theme::Palette;
use crate::widgets::{button, primary, segmented};
use crate::window::MainWindow;
use crate::window::history::now_ms;
use regras::{Contagens, Filtro, Visivel};

actions!(result_diff, [FecharComparacao]);

pub(crate) fn bind_keys(cx: &mut App) {
    // Esc fecha a comparação e devolve o foco ao editor (o contexto é mais fundo que a aba).
    cx.bind_keys([KeyBinding::new("escape", FecharComparacao, Some("ResultDiff"))]);
}

/// Um resultado de uma aba, como estava ao abrir a comparação. Copiar é barato: a grade sem paginação
/// já guarda as linhas num `Arc` (o mesmo que ela usa); a paginada guarda só o arquivo das linhas e
/// os offsets que já estavam carregados.
#[derive(Clone)]
pub(crate) struct Copia {
    pub titulo: SharedString,
    /// Posição da aba na barra (a partir de 1), só quando o título se repete entre as abas listadas.
    pub aba: Option<usize>,
    /// `usuário@host:porta/banco`, sem senha (o rótulo do cabeçalho da janela).
    pub conexao: String,
    pub banco: String,
    /// Quando o resultado chegou (ms desde 1970, como o histórico): a tela diz "há N min". Essa idade
    /// decide qual é o "antes".
    pub quando: u64,
    /// Chave primária que a grade conhece, pelo nome das colunas (vazia se não conhece).
    pub pk: Vec<String>,
    /// Havia edições não gravadas na grade: elas não entram na comparação.
    pub pendentes: bool,
    /// Veio cortado pelo limite de linhas, ou ainda tem páginas por buscar.
    pub cortado: bool,
    pub(crate) origem: Origem,
}

#[derive(Clone)]
pub(crate) enum Origem {
    Pronta(Arc<ResultSet>),
    /// Grade paginada: `modelo` tem colunas e origens, `paginas` lê as linhas do arquivo do cursor.
    Paginada {
        modelo: Arc<ResultSet>,
        paginas: Arc<ChartPages>,
    },
}

impl Copia {
    /// O título na tela: `título (aba N)` quando o título se repete entre as abas.
    fn rotulo(&self) -> String {
        match self.aba {
            Some(posicao) => format!("{} (aba {posicao})", self.titulo),
            None => self.titulo.to_string(),
        }
    }

    /// As linhas desta cópia. Na grade paginada, lê o arquivo (pode demorar: chame em segundo plano)
    /// e leva só o que já estava carregado.
    fn ler(&self) -> Result<Arc<ResultSet>, String> {
        match &self.origem {
            Origem::Pronta(set) => Ok(set.clone()),
            Origem::Paginada { modelo, paginas } => {
                let rows: Vec<Row> = paginas.rows().collect::<Result<_, String>>()?;
                let mut set = (**modelo).clone();
                set.rows = rows;
                set.truncated = self.cortado;
                Ok(Arc::new(set))
            }
        }
    }
}

/// Uma comparação pronta: o diff e os dois resultados que ele indexa (para mostrar e para copiar).
pub(crate) struct Comparacao {
    diff: Diferenca,
    antes: Arc<ResultSet>,
    depois: Arc<ResultSet>,
    contagens: Contagens,
    colunas: Vec<lista::Coluna>,
}

/// Nomes de coluna como aparecem na tela: cada um cortado, separados por vírgula.
fn nomes_na_tela(nomes: &[String]) -> String {
    nomes.iter().map(|n| lista::trecho(n, 0)).collect::<Vec<_>>().join(", ")
}

/// A comparação em si, sem tela: roda em segundo plano.
fn calcular(antes: Arc<ResultSet>, depois: Arc<ResultSet>, chave: &[String]) -> Result<Comparacao, String> {
    let diff = {
        let a = Resultado { colunas: &antes.columns, linhas: &antes.rows, truncado: antes.truncated };
        let b = Resultado { colunas: &depois.columns, linhas: &depois.rows, truncado: depois.truncated };
        comparar(&a, &b, chave).map_err(|e| e.to_string())?
    };
    Ok(Comparacao { contagens: Contagens::de(&diff), colunas: lista::colunas(&diff), diff, antes, depois })
}

/// A aba atual é o "antes" quando o resultado dela é mais antigo. No empate, é o "depois".
fn minha_e_antes(minha: u64, outra: u64) -> bool {
    minha < outra
}

/// Para cada aba listada (título e posição na barra, a partir de 1), a posição a mostrar: só quando o
/// título se repete entre as listadas. Assim duas abas com o mesmo título não ficam iguais na tela.
fn posicoes_de_repetidos(abas: &[(SharedString, usize)]) -> Vec<Option<usize>> {
    abas.iter()
        .map(|(titulo, posicao)| {
            let repetido = abas.iter().filter(|(outro, _)| outro == titulo).count() > 1;
            repetido.then_some(*posicao)
        })
        .collect()
}

/// O diálogo da comparação: escolhe a outra aba, a chave, e mostra o resultado.
pub struct ResultDiffView {
    origem: WeakEntity<Tab>,
    /// A aba de onde o diálogo saiu; `None` se ela não mostra uma grade.
    mine: Option<Copia>,
    /// As outras abas com resultado em grade, na ordem das abas.
    outras: Vec<Copia>,
    escolhida: Option<usize>,
    /// As linhas já lidas de cada aba. A desta aba fica guardada para trocar a outra sem reler.
    lida_minha: Option<Arc<ResultSet>>,
    lida_outra: Option<Arc<ResultSet>>,
    /// A aba atual é o "antes" (ver `minha_e_antes`); "⇄ Trocar lados" inverte.
    minha_antes: bool,
    comuns: Vec<String>,
    chave: Vec<String>,
    comparacao: Option<Rc<Comparacao>>,
    visiveis: Rc<[Visivel]>,
    filtro: Filtro,
    erro: Option<SharedString>,
    /// "Lendo as linhas…" ou "Comparando…" enquanto o segundo plano trabalha.
    andamento: Option<&'static str>,
    /// Aviso passageiro ("Diferenças copiadas").
    aviso: Option<SharedString>,
    focus: FocusHandle,
    /// O trabalho em segundo plano: trocar a chave substitui; fechar descarta.
    task: Task<()>,
    /// Redesenha a cada segundo: a idade da cópia ("há N min", ver `age_label`) muda sem a tela mudar.
    _tick_task: Task<()>,
}

impl ResultDiffView {
    fn new(origem: WeakEntity<Tab>, mine: Option<Copia>, outras: Vec<Copia>, cx: &mut Context<Self>) -> Self {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            origem,
            mine,
            outras,
            escolhida: None,
            lida_minha: None,
            lida_outra: None,
            minha_antes: true,
            comuns: Vec::new(),
            chave: Vec::new(),
            comparacao: None,
            visiveis: Rc::from(Vec::<Visivel>::new()),
            filtro: Filtro::Todas,
            erro: None,
            andamento: None,
            aviso: None,
            focus: cx.focus_handle(),
            task: Task::ready(()),
            _tick_task: tick,
        }
    }

    /// Abre o diálogo a partir de `origem`: a aba atual é uma das duas comparadas e `outras` são as
    /// opções. Com resultado, a aba fica marcada como "com comparação aberta" enquanto o diálogo existir
    /// (ver `Tab::comparing`). Sem resultado, o diálogo só explica e a aba segue livre.
    pub(crate) fn abrir(
        origem: &Entity<Tab>,
        mine: Option<Copia>,
        outras: Vec<Copia>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let com_resultado = mine.is_some();
        let view = cx.new(|cx| Self::new(origem.downgrade(), mine, outras, cx));
        if com_resultado {
            origem.update(cx, |tab, _| tab.attach_compare(view.downgrade()));
        }
        let focus = view.read(cx).focus.clone();
        window.open_dialog(cx, {
            let view = view.clone();
            move |dialog, _, _| {
                // sem o X e sem o clique fora: só Esc e o botão "Fechar" saem, e os dois passam por `fechar`.
                // Assim a aba não fica presa a uma comparação que o diálogo já fechou sem avisar.
                // O on_close é a rede de segurança para qualquer outro fechamento (idempotente).
                let eu = view.downgrade();
                dialog
                    .title("Comparar resultados")
                    .w(px(1000.))
                    .close_button(false)
                    .overlay_closable(false)
                    .child(view.clone())
                    .on_close(move |_, window, cx| {
                        _ = eu.update(cx, |v, cx| v.soltar(window, cx));
                    })
            }
        });
        window.focus(&focus, cx);
    }

    /// As duas leituras na ordem da comparação, `(antes, depois)`. `None` antes de ler as duas.
    fn pares(&self) -> Option<(Arc<ResultSet>, Arc<ResultSet>)> {
        let minha = self.lida_minha.clone()?;
        let outra = self.lida_outra.clone()?;
        Some(self.na_ordem(minha, outra))
    }

    /// Põe o valor desta aba e o da outra na ordem da comparação: `(antes, depois)`.
    fn na_ordem<T>(&self, minha: T, outra: T) -> (T, T) {
        if self.minha_antes { (minha, outra) } else { (outra, minha) }
    }

    /// As cópias na ordem da comparação, `(antes, depois)`. A outra só existe depois de escolhida.
    fn copias_na_ordem(&self) -> (Option<&Copia>, Option<&Copia>) {
        let outra = self.escolhida.and_then(|i| self.outras.get(i));
        self.na_ordem(self.mine.as_ref(), outra)
    }

    /// Escolheu uma aba: lê as duas em segundo plano (a desta aba só na primeira vez) e compara com a
    /// chave que já vem marcada, se houver. A ordem (antes/depois) sai da hora de cada resultado.
    fn escolher(&mut self, i: usize, cx: &mut Context<Self>) {
        let (Some(mine), Some(outra)) = (self.mine.clone(), self.outras.get(i).cloned()) else { return };
        self.escolhida = Some(i);
        self.minha_antes = minha_e_antes(mine.quando, outra.quando);
        self.comparacao = None;
        self.visiveis = Rc::from(Vec::<Visivel>::new());
        self.erro = None;
        self.aviso = None;
        self.andamento = Some("Lendo as linhas…");
        let ja_lida = self.lida_minha.clone();
        self.task = cx.spawn(async move |this, cx| {
            let lidas = cx
                .background_spawn(async move {
                    let minha = match ja_lida {
                        Some(set) => Ok(set),
                        None => mine.ler(),
                    };
                    (minha, outra.ler())
                })
                .await;
            _ = this.update(cx, |view, cx| view.recebeu_leitura(lidas, cx));
        });
        cx.notify();
    }

    fn recebeu_leitura(
        &mut self,
        lidas: (Result<Arc<ResultSet>, String>, Result<Arc<ResultSet>, String>),
        cx: &mut Context<Self>,
    ) {
        self.andamento = None;
        match lidas {
            (Ok(minha), Ok(outra)) => {
                let mine_pk = self.mine.as_ref().map(|c| c.pk.as_slice()).unwrap_or(&[]);
                let outra_pk = self.escolhida.and_then(|i| self.outras.get(i)).map(|c| c.pk.as_slice()).unwrap_or(&[]);
                let (pk_antes, pk_depois) = self.na_ordem(mine_pk, outra_pk);
                let (antes, depois) = self.na_ordem(minha.clone(), outra.clone());
                let chave = regras::chave_inicial(pk_antes, pk_depois, &antes.columns, &depois.columns);
                self.comuns = regras::colunas_em_comum(&antes.columns, &depois.columns);
                // a chave pré-marcada só entra se a pessoa ainda não escolheu uma (pode ter marcado antes da leitura acabar)
                if self.chave.is_empty() {
                    self.chave = chave;
                }
                self.lida_minha = Some(minha);
                self.lida_outra = Some(outra);
                self.comparar(cx);
            }
            (Err(erro), _) | (_, Err(erro)) => {
                self.erro = Some(format!("Não foi possível ler as linhas: {erro}").into());
                cx.notify();
            }
        }
    }

    /// Compara com a chave atual, na ordem antes/depois. Sem chave não compara: a tela pede a chave.
    fn comparar(&mut self, cx: &mut Context<Self>) {
        self.comparacao = None;
        self.visiveis = Rc::from(Vec::<Visivel>::new());
        self.erro = None;
        self.aviso = None;
        let Some((antes, depois)) = self.pares() else {
            cx.notify();
            return;
        };
        if regras::sem_chave(&self.chave).is_some() {
            self.andamento = None;
            cx.notify();
            return;
        }
        let chave = self.chave.clone();
        self.andamento = Some("Comparando…");
        self.task = cx.spawn(async move |this, cx| {
            let feito = cx.background_spawn(async move { calcular(antes, depois, &chave) }).await;
            _ = this.update(cx, |view, cx| view.recebeu_comparacao(feito, cx));
        });
        cx.notify();
    }

    fn recebeu_comparacao(&mut self, feito: Result<Comparacao, String>, cx: &mut Context<Self>) {
        self.andamento = None;
        match feito {
            Ok(comparacao) => {
                self.visiveis = regras::visiveis(&comparacao.diff, self.filtro).into();
                self.comparacao = Some(Rc::new(comparacao));
            }
            Err(erro) => self.erro = Some(erro.into()),
        }
        cx.notify();
    }

    fn mudar_filtro(&mut self, filtro: Filtro, cx: &mut Context<Self>) {
        self.filtro = filtro;
        if let Some(comparacao) = &self.comparacao {
            self.visiveis = regras::visiveis(&comparacao.diff, filtro).into();
        }
        cx.notify();
    }

    /// Marca ou desmarca uma coluna de chave e compara de novo.
    fn alternar_chave(&mut self, nome: &str, cx: &mut Context<Self>) {
        match self.chave.iter().position(|c| c == nome) {
            Some(i) => {
                self.chave.remove(i);
            }
            None => self.chave.push(nome.to_string()),
        }
        self.comparar(cx);
    }

    /// "⇄ Trocar lados": a aba atual passa para o outro lado (antes ↔ depois). As leituras ficam, então
    /// a comparação roda de novo com a mesma chave e contagens, símbolos e cópia acompanham a troca.
    fn trocar_lados(&mut self, cx: &mut Context<Self>) {
        self.minha_antes = !self.minha_antes;
        self.comparar(cx);
    }

    /// Volta à escolha da outra aba (o resultado desta aba continua lido).
    fn trocar(&mut self, cx: &mut Context<Self>) {
        self.escolhida = None;
        self.lida_outra = None;
        self.comuns.clear();
        self.chave.clear();
        self.comparacao = None;
        self.visiveis = Rc::from(Vec::<Visivel>::new());
        self.erro = None;
        self.andamento = None;
        self.aviso = None;
        self.task = Task::ready(());
        cx.notify();
    }

    /// Copia o texto das diferenças: o mesmo que `exportar_texto` gera para a comparação na tela.
    fn copiar(&mut self, cx: &mut Context<Self>) {
        let Some(comparacao) = &self.comparacao else { return };
        let antes = Resultado {
            colunas: &comparacao.antes.columns,
            linhas: &comparacao.antes.rows,
            truncado: comparacao.antes.truncated,
        };
        let depois = Resultado {
            colunas: &comparacao.depois.columns,
            linhas: &comparacao.depois.rows,
            truncado: comparacao.depois.truncated,
        };
        let texto = comparacao.diff.exportar_texto(&antes, &depois, LIMITE_TEXTO);
        cx.write_to_clipboard(ClipboardItem::new_string(texto));
        self.aviso = Some("Diferenças copiadas.".into());
        cx.notify();
    }

    /// Fecha o diálogo (Esc, botão "Fechar") e solta a comparação.
    fn fechar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        self.soltar(window, cx);
    }

    /// Descarta o trabalho em segundo plano, solta a aba e devolve o foco ao editor dela. Chamado também
    /// pelo `on_close` do diálogo, então pode rodar mais de uma vez: não faz mal.
    fn soltar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = Task::ready(());
        if let Some(origem) = self.origem.upgrade() {
            origem.update(cx, |tab, _| tab.detach_compare());
            let editor = origem.read(cx).editor.clone();
            window.focus(&editor.focus_handle(cx), cx);
            // a releitura que um salvar deixou pendente roda depois que o diálogo sai (abrir outra
            // confirmação enquanto ele ainda está na tela não funciona)
            let tab = origem.downgrade();
            window.defer(cx, move |window, cx| {
                _ = tab.update(cx, |tab, cx| tab.retomar_releitura(window, cx));
            });
        }
    }

    fn resumo(&self, p: &Palette) -> impl IntoElement {
        let linha = |rotulo: &str, copia: Option<&Copia>, vazio: &str| {
            let texto = match copia {
                Some(c) => {
                    let banco = if c.banco.is_empty() { "sem banco".to_string() } else { format!("banco {}", c.banco) };
                    let cortado = if c.cortado { " · cortado" } else { "" };
                    let pendentes = if c.pendentes { " · edições não gravadas ficam de fora" } else { "" };
                    format!(
                        "{rotulo}: {} · {} · {banco} · capturado {}{cortado}{pendentes}",
                        c.rotulo(),
                        c.conexao,
                        age_label(now_ms(), c.quando)
                    )
                }
                None => format!("{rotulo}: {vazio}"),
            };
            div().text_size(px(12.5)).text_color(p.mut_).child(texto)
        };
        let (antes, depois) = self.copias_na_ordem();
        let mut bloco = div().flex().flex_col().gap_1();
        if self.escolhida.is_none() {
            // antes de escolher, ainda não há par: a ordem antes/depois não existe
            bloco = bloco.child(linha("Esta aba", self.mine.as_ref(), "sem resultado em grade")).child(linha(
                "Outra aba",
                None,
                "escolha abaixo",
            ));
        } else {
            bloco = bloco.child(linha("Antes", antes, "esta aba não tem resultado em grade")).child(linha(
                "Depois",
                depois,
                "escolha a outra aba",
            ));
        }
        // o aviso de corte vale com a comparação na tela: é ele que diz que "removida" pode faltar
        if self.comparacao.is_some() {
            let antes_cortado = antes.is_some_and(|c| c.cortado);
            let depois_cortado = depois.is_some_and(|c| c.cortado);
            if let Some(aviso) = regras::aviso_corte(antes_cortado, depois_cortado) {
                bloco = bloco.child(
                    div()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .border_l_4()
                        .border_color(p.warn)
                        .bg(p.bg2)
                        .text_size(px(12.5))
                        .text_color(p.warn)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(aviso),
                );
            }
        }
        bloco
    }

    /// A escolha da outra aba: uma opção por aba com resultado em grade.
    fn escolha_de_aba(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mut lista = div().flex().flex_col().gap_1();
        for (i, copia) in self.outras.iter().enumerate() {
            let banco = if copia.banco.is_empty() { "sem banco".to_string() } else { format!("banco {}", copia.banco) };
            let cortado = if copia.cortado { " · cortado" } else { "" };
            lista = lista.child(
                button(("diff-aba", i), p)
                    .w_full()
                    .justify_start()
                    .on_click(cx.listener(move |this, _, _, cx| this.escolher(i, cx)))
                    .child(format!(
                        "{} · {} · {banco} · {}{cortado}",
                        copia.rotulo(),
                        copia.conexao,
                        age_label(now_ms(), copia.quando)
                    ))
                    .test_support(),
            );
        }
        div().flex().flex_col().gap_2().child("Escolha a outra aba para comparar com esta:").child(lista)
    }

    /// As colunas de chave: as que as duas abas têm. Marcada, a coluna vira a chave da comparação.
    fn chaves(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mut linha = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().text_size(px(12.5)).text_color(p.mut_).child("Chave:"));
        for (i, nome) in self.comuns.iter().enumerate() {
            let marcada = self.chave.contains(nome);
            let rotulo = format!("{} {}", if marcada { "✓" } else { "○" }, lista::trecho(nome, 0));
            let nome = nome.clone();
            let id = ("diff-chave", i);
            let botao = if marcada { primary(id, p) } else { button(id, p) };
            linha = linha.child(
                botao
                    .on_click(cx.listener(move |this, _, _, cx| this.alternar_chave(&nome, cx)))
                    .child(rotulo)
                    .test_support(),
            );
        }
        if self.comuns.is_empty() {
            linha = linha.child(div().text_size(px(12.5)).text_color(p.mut_).child("nenhuma coluna em comum"));
        }
        linha
    }

    fn corpo(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let aviso = |texto: &str| div().p(px(16.)).text_color(p.mut_).child(texto.to_string());
        if self.mine.is_none() {
            return aviso("Esta aba ainda não tem um resultado em grade. Execute uma consulta nela e abra a comparação de novo; nada é executado aqui.")
                .into_any_element();
        }
        if self.outras.is_empty() {
            return aviso("Nenhuma outra aba tem um resultado em grade. Execute a consulta em outra aba (Ctrl+Enter) e abra a comparação de novo; esta tela só compara o que já está na tela das duas abas.")
                .into_any_element();
        }
        if self.escolhida.is_none() {
            return self.escolha_de_aba(p, cx).into_any_element();
        }
        let mut corpo = div().flex().flex_col().gap_2().flex_1().min_h_0().child(self.chaves(p, cx));
        if let Some(erro) = &self.erro {
            corpo = corpo.child(div().text_color(p.err).text_size(px(12.5)).child(erro.clone()));
        } else if let Some(motivo) = regras::sem_chave(&self.chave).filter(|_| self.andamento.is_none()) {
            corpo = corpo.child(div().text_color(p.warn).text_size(px(12.5)).child(motivo));
        } else if let Some(andamento) = self.andamento {
            corpo = corpo.child(div().p(px(16.)).text_color(p.mut_).child(andamento));
        }
        let Some(comparacao) = self.comparacao.clone() else {
            return corpo.into_any_element();
        };
        let c = &comparacao.contagens;
        let contagens = format!(
            "Iguais: {} (só contagem) · alteradas: {} · removidas: {} · novas: {} · indeterminadas: {}",
            c.iguais, c.alteradas, c.removidas, c.novas, c.indeterminadas
        );
        let itens: Vec<(Filtro, String)> =
            Filtro::TODOS.iter().map(|&f| (f, format!("{} {}", f.rotulo(), c.do_filtro(f)))).collect();
        let eu = cx.entity().downgrade();
        let filtro = segmented("diff-filtro", &itens, self.filtro, p, move |f, _, cx| {
            _ = eu.update(cx, |view, cx| view.mudar_filtro(f, cx));
        });
        corpo = corpo.child(div().text_size(px(12.5)).text_color(p.mut_).child(contagens)).child(filtro);
        let mut colunas_so = Vec::new();
        if !comparacao.diff.so_antes.is_empty() {
            colunas_so.push(format!("só no antes: {}", nomes_na_tela(&comparacao.diff.so_antes)));
        }
        if !comparacao.diff.so_depois.is_empty() {
            colunas_so.push(format!("só no depois: {}", nomes_na_tela(&comparacao.diff.so_depois)));
        }
        if !colunas_so.is_empty() {
            corpo = corpo.child(div().text_size(px(12.5)).text_color(p.mut_).child(colunas_so.join(" · ")));
        }
        if self.visiveis.is_empty() {
            let texto = if comparacao.diff.linhas.is_empty() {
                "Nenhuma linha diferente."
            } else {
                "Nenhuma diferença neste filtro."
            };
            return corpo.child(div().p(px(16.)).text_color(p.mut_).child(texto)).into_any_element();
        }
        let tabela = lista::lista(comparacao, self.visiveis.clone(), p, cx);
        corpo
            .child(div().h(px(380.)).w_full().min_h_0().border_1().border_color(p.line).rounded(px(6.)).child(tabela))
            .into_any_element()
    }

    fn acoes(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mut linha = div().flex().items_center().gap_2().child(
            button("diff-fechar", p)
                .on_click(cx.listener(|this, _, window, cx| this.fechar(window, cx)))
                .child("Fechar (Esc)")
                .test_support(),
        );
        if self.escolhida.is_some() {
            linha = linha.child(
                button("diff-trocar", p).on_click(cx.listener(|this, _, _, cx| this.trocar(cx))).child("Trocar aba"),
            );
        }
        if self.pares().is_some() {
            linha = linha.child(
                button("diff-lados", p)
                    .on_click(cx.listener(|this, _, _, cx| this.trocar_lados(cx)))
                    .child("⇄ Trocar lados")
                    .test_support(),
            );
        }
        if self.comparacao.is_some() {
            linha = linha.child(
                button("diff-copiar", p)
                    .on_click(cx.listener(|this, _, _, cx| this.copiar(cx)))
                    .child("Copiar diferenças"),
            );
        }
        if let Some(aviso) = &self.aviso {
            linha = linha.child(div().text_size(px(12.5)).text_color(p.ok).child(aviso.clone()));
        }
        linha
    }
}

impl Render for ResultDiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        div()
            .key_context("ResultDiff")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &FecharComparacao, window, cx| this.fechar(window, cx)))
            .flex()
            .flex_col()
            .gap_3()
            .text_color(p.fg)
            .child(self.resumo(&p))
            .child(self.corpo(&p, cx))
            .child(self.acoes(&p, cx))
    }
}

impl MainWindow {
    /// "Comparar resultado com outra aba…" (paleta) e o botão da barra de resultado: a aba `origem` é
    /// uma das duas comparadas (a ordem sai da hora de cada resultado); cada outra aba com resultado em
    /// grade é uma opção. Nada é executado.
    pub(crate) fn compare_tabs(&mut self, origem: &Entity<Tab>, window: &mut Window, cx: &mut Context<Self>) {
        // já há uma comparação aberta nesta aba: abrir outra trocaria a view que a aba conhece
        if origem.read(cx).comparing() {
            return;
        }
        // as abas com resultado em grade, com a posição na barra (para título repetido)
        let mut listadas = Vec::new();
        for (i, tab) in self.tabs().iter().enumerate() {
            if let Some(copia) = tab.read(cx).comparable_copy(cx) {
                listadas.push((i, tab.entity_id() == origem.entity_id(), copia));
            }
        }
        let titulos: Vec<(SharedString, usize)> = listadas.iter().map(|(i, _, c)| (c.titulo.clone(), i + 1)).collect();
        let mut mine = None;
        let mut outras = Vec::new();
        for ((_, e_origem, mut copia), aba) in listadas.into_iter().zip(posicoes_de_repetidos(&titulos)) {
            copia.aba = aba;
            if e_origem {
                mine = Some(copia);
            } else {
                outras.push(copia);
            }
        }
        ResultDiffView::abrir(origem, mine, outras, window, cx);
    }

    pub(crate) fn compare_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab().clone();
        self.compare_tabs(&tab, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{Bounds, Subscription, TestAppContext, WindowBounds, WindowOptions, point, size};

    use crate::connection::Connection;
    use crate::tab::TabEvent;

    /// Duas abas e, opcionalmente, o diálogo renderizado (para o Esc chegar nele).
    struct Janela {
        abas: [Entity<Tab>; 2],
        vista: Option<Entity<ResultDiffView>>,
    }

    impl Render for Janela {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // a view vem antes: a aba ocupa a altura toda e empurraria a comparação para fora da janela
            div().size_full().children(self.vista.clone()).child(self.abas[0].clone())
        }
    }

    fn conjunto(colunas: &[&str], linhas: &[&[Option<&str>]]) -> ResultSet {
        ResultSet {
            columns: colunas.iter().map(|c| c.to_string()).collect(),
            rows: linhas.iter().map(|l| l.iter().map(|c| c.map(Into::into)).collect::<Row>()).collect(),
            ..Default::default()
        }
    }

    /// Antes: 1 igual, 2 alterada, 3 removida. Depois: 1 igual, 2 com outro nome, 4 nova.
    fn antes() -> ResultSet {
        conjunto(&["id", "nome"], &[&[Some("1"), Some("a")], &[Some("2"), Some("b")], &[Some("3"), Some("c")]])
    }

    fn depois() -> ResultSet {
        conjunto(&["id", "nome"], &[&[Some("1"), Some("a")], &[Some("2"), Some("B")], &[Some("4"), Some("d")]])
    }

    fn abrir_janela(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<Janela>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(700.))))),
            ..Default::default()
        };
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@localhost").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Janela {
                    abas: ["SELECT 1", "SELECT 2"].map(|sql| cx.new(|cx| Tab::new(sql, &connection, window, cx))),
                    vista: None,
                })
            })
            .unwrap()
        })
    }

    fn quadro(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn compara_sem_executar_e_fecha_devolvendo_o_foco_ao_editor(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        cx.update_window(handle, |_, window, cx| {
            let [a, b] = janela.read(cx).abas.clone();
            a.update(cx, |t, cx| t.show_result_for_test(antes(), window, cx));
            b.update(cx, |t, cx| t.show_result_for_test(depois(), window, cx));
        })
        .unwrap();
        quadro(cx, handle);

        // a comparação abre a partir da primeira aba, com a segunda como opção
        let vista = cx
            .update_window(handle, |_, window, cx| {
                let [a, b] = janela.read(cx).abas.clone();
                let mine = a.read(cx).comparable_copy(cx).expect("aba com grade");
                let outra = b.read(cx).comparable_copy(cx).expect("aba com grade");
                let vista = cx.new(|cx| ResultDiffView::new(a.downgrade(), Some(mine), vec![outra], cx));
                a.update(cx, |t, _| t.attach_compare(vista.downgrade()));
                janela.update(cx, |j, cx| {
                    j.vista = Some(vista.clone());
                    cx.notify();
                });
                let focus = vista.read(cx).focus.clone();
                window.focus(&focus, cx);
                vista
            })
            .unwrap();
        quadro(cx, handle);
        assert!(cx.read(|cx| a_aba_tem_comparacao(&janela, cx)));

        // sem chave escolhida não compara: a leitura acaba e a comparação fica vazia
        cx.update_window(handle, |_, _, cx| vista.update(cx, |v, cx| v.escolher(0, cx))).unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| vista.read(cx).comparacao.is_none()), "sem chave não compara");
        assert!(cx.read(|cx| vista.read(cx).pares().is_some()), "as duas leituras ficaram prontas");

        // marcar a chave compara; contagens e filtro seguem o núcleo
        cx.update_window(handle, |_, _, cx| vista.update(cx, |v, cx| v.alternar_chave("id", cx))).unwrap();
        cx.run_until_parked();
        let contagens =
            cx.read(|cx| vista.read(cx).comparacao.as_ref().map(|c| c.contagens)).expect("comparação pronta");
        assert_eq!((contagens.iguais, contagens.alteradas, contagens.removidas, contagens.novas), (1, 1, 1, 1));
        cx.update_window(handle, |_, _, cx| vista.update(cx, |v, cx| v.mudar_filtro(Filtro::Novas, cx))).unwrap();
        assert_eq!(cx.read(|cx| vista.read(cx).visiveis.len()), 1);

        // Esc fecha: o foco volta ao editor da aba de origem
        cx.update_window(handle, |_, window, cx| {
            let focus = vista.read(cx).focus.clone();
            window.focus(&focus, cx);
        })
        .unwrap();
        cx.simulate_keystrokes(handle, "escape");
        quadro(cx, handle);
        let focado = cx
            .update_window(handle, |_, window, cx| {
                let [a, _] = janela.read(cx).abas.clone();
                let editor = a.read(cx).editor.clone();
                editor.focus_handle(cx).is_focused(window)
            })
            .unwrap();
        assert!(focado, "o editor da aba de origem recebe o foco de volta");
        assert!(!cx.read(|cx| a_aba_tem_comparacao(&janela, cx)), "fechada, a aba volta a executar");
    }

    fn a_aba_tem_comparacao(janela: &Entity<Janela>, cx: &App) -> bool {
        let [a, _] = &janela.read(cx).abas;
        a.read(cx).comparing()
    }

    #[gpui_kit::test]
    fn com_a_comparacao_aberta_o_editor_nao_executa(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        cx.update_window(handle, |_, window, cx| {
            let [a, b] = janela.read(cx).abas.clone();
            a.update(cx, |t, cx| t.show_result_for_test(antes(), window, cx));
            b.update(cx, |t, cx| t.show_result_for_test(depois(), window, cx));
        })
        .unwrap();
        quadro(cx, handle);

        let vista = cx
            .update_window(handle, |_, _, cx| {
                let [a, b] = janela.read(cx).abas.clone();
                let mine = a.read(cx).comparable_copy(cx);
                let outras = vec![b.read(cx).comparable_copy(cx).expect("aba com grade")];
                let vista = cx.new(|cx| ResultDiffView::new(a.downgrade(), mine, outras, cx));
                a.update(cx, |t, _| t.attach_compare(vista.downgrade()));
                vista
            })
            .unwrap();
        assert!(cx.read(|cx| janela.read(cx).abas[0].read(cx).comparing()));

        // Executar e o atalho chegam em Tab::run: com a comparação aberta, nada sai da grade
        cx.update_window(handle, |_, window, cx| {
            let a = janela.read(cx).abas[0].clone();
            a.update(cx, |t, cx| {
                t.run(false, window, cx);
                t.run_script(window, cx);
            });
            let a = janela.read(cx).abas[0].clone();
            assert!(a.read(cx).resultado_em_grade_para_teste(), "a grade continua a mesma e nada executa");
        })
        .unwrap();
        quadro(cx, handle);
        assert!(cx.read(|cx| vista.read(cx).comparacao.is_none()));

        // fechar a view (o diálogo sai da tela) libera a aba
        drop(vista);
        cx.run_until_parked();
        assert!(!cx.read(|cx| janela.read(cx).abas[0].read(cx).comparing()));
    }

    #[gpui_kit::test]
    fn trocar_a_outra_aba_depois_nao_muda_a_comparacao_aberta(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        cx.update_window(handle, |_, window, cx| {
            let [a, b] = janela.read(cx).abas.clone();
            a.update(cx, |t, cx| t.show_result_for_test(antes(), window, cx));
            b.update(cx, |t, cx| t.show_result_for_test(depois(), window, cx));
        })
        .unwrap();
        quadro(cx, handle);

        let vista = cx
            .update_window(handle, |_, _, cx| {
                let [a, b] = janela.read(cx).abas.clone();
                let mine = a.read(cx).comparable_copy(cx);
                let outras = vec![b.read(cx).comparable_copy(cx).expect("aba com grade")];
                cx.new(|cx| ResultDiffView::new(a.downgrade(), mine, outras, cx))
            })
            .unwrap();
        cx.update_window(handle, |_, _, cx| {
            vista.update(cx, |v, cx| {
                v.escolher(0, cx);
                v.alternar_chave("id", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let antes_depois = cx.read(|cx| vista.read(cx).comparacao.clone()).expect("comparação pronta");

        // a outra aba roda outra consulta (troca o resultado): a comparação aberta não muda
        cx.update_window(handle, |_, window, cx| {
            let b = janela.read(cx).abas[1].clone();
            b.update(cx, |t, cx| t.show_result_for_test(conjunto(&["id"], &[&[Some("9")]]), window, cx));
        })
        .unwrap();
        quadro(cx, handle);
        let depois_troca = cx.read(|cx| vista.read(cx).comparacao.clone()).expect("comparação continua");
        assert!(Rc::ptr_eq(&antes_depois, &depois_troca));
        assert_eq!(depois_troca.contagens.novas, 1);
    }

    /// A view com a aba 0 como "esta aba" e a 1 como opção, ainda sem estar no diálogo. A aba 0 foi
    /// capturada antes, então é o "antes": as datas fixas evitam que dois `now_ms` empatem.
    fn vista_entre(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        janela: &Entity<Janela>,
    ) -> Entity<ResultDiffView> {
        vista_com_datas(cx, handle, janela, 1, 2)
    }

    /// Como `vista_entre`, com a data de captura de cada aba. A mais antiga vira o "antes".
    fn vista_com_datas(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        janela: &Entity<Janela>,
        quando_mine: u64,
        quando_outra: u64,
    ) -> Entity<ResultDiffView> {
        cx.update_window(handle, |_, _, cx| {
            let [a, b] = janela.read(cx).abas.clone();
            // a hora de chegada da grade (não a da comparação) é o que a cópia leva
            a.update(cx, |t, _| t.definir_chegada_para_teste(quando_mine));
            b.update(cx, |t, _| t.definir_chegada_para_teste(quando_outra));
            let mine = a.read(cx).comparable_copy(cx);
            let outra = b.read(cx).comparable_copy(cx).expect("aba com grade");
            cx.new(|cx| ResultDiffView::new(a.downgrade(), mine, vec![outra], cx))
        })
        .unwrap()
    }

    /// Uma cópia sintética, para o que não precisa da tela (título, posição e idade).
    fn copia(titulo: &str, quando: u64) -> Copia {
        Copia {
            titulo: titulo.into(),
            aba: None,
            conexao: "usuario@localhost:3306".into(),
            banco: "loja".into(),
            quando,
            pk: Vec::new(),
            pendentes: false,
            cortado: false,
            origem: Origem::Pronta(Arc::new(antes())),
        }
    }

    #[test]
    fn a_aba_mais_antiga_e_o_antes_e_no_empate_a_atual_e_o_depois() {
        assert!(minha_e_antes(1, 2), "a atual capturada primeiro é o antes");
        assert!(!minha_e_antes(2, 1), "a atual mais nova é o depois");
        assert!(!minha_e_antes(5, 5), "no empate, a aba atual é o depois");
    }

    #[test]
    fn titulo_repetido_mostra_a_posicao_da_aba() {
        let abas: Vec<(SharedString, usize)> =
            vec![("SELECT 1".into(), 1), ("SELECT 2".into(), 2), ("SELECT 1".into(), 3)];
        assert_eq!(posicoes_de_repetidos(&abas), vec![Some(1), None, Some(3)]);

        let mut c = copia("SELECT 1", 0);
        assert_eq!(c.rotulo(), "SELECT 1");
        c.aba = Some(3);
        assert_eq!(c.rotulo(), "SELECT 1 (aba 3)");
    }

    /// Mostra os dois resultados nas abas (com a tabela, se houver) e espera o quadro.
    fn mostrar(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        janela: &Entity<Janela>,
        tabela: Option<mygui_db::edit::TableEdit>,
    ) {
        cx.update_window(handle, |_, window, cx| {
            let [a, b] = janela.read(cx).abas.clone();
            a.update(cx, |t, cx| t.show_result_editable_for_test(antes(), tabela.clone(), window, cx));
            b.update(cx, |t, cx| t.show_result_editable_for_test(depois(), tabela.clone(), window, cx));
        })
        .unwrap();
        quadro(cx, handle);
    }

    #[gpui_kit::test]
    fn clicar_na_aba_e_na_chave_mostra_a_lista_com_altura(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        mostrar(cx, handle, &janela, None);
        let vista = vista_entre(cx, handle, &janela);
        cx.update_window(handle, |_, _, cx| {
            janela.update(cx, |j, cx| {
                j.vista = Some(vista.clone());
                cx.notify();
            });
        })
        .unwrap();
        quadro(cx, handle);

        // clicar na outra aba escolhe a aba; a leitura roda em segundo plano
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("diff-aba", 0usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| vista.read(cx).escolhida), Some(0), "o clique na aba escolhe a aba");
        quadro(cx, handle);

        // clicar na chave (a única coluna em comum com a 'id' de cada lado) compara
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("diff-chave", 0usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| vista.read(cx).comparacao.is_some()), "o clique na chave compara");
        quadro(cx, handle);

        // a primeira linha da lista só existe se a lista tem altura: com altura zero nenhuma linha é montada
        let linha = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.find(("diff-linha", 0usize)).bounds().size.height
            })
            .unwrap();
        assert!(linha > px(0.), "a primeira linha da lista precisa ter altura na tela");
    }

    #[gpui_kit::test]
    fn a_chave_primaria_da_grade_vem_marcada_sem_escolher(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        let tabela = mygui_db::edit::TableEdit {
            db: "loja".into(),
            table: "clientes".into(),
            keys: vec![(0, mygui_db::edit::KeyKind::Integer)],
            editable: vec![1],
            not_null: Vec::new(),
        };
        mostrar(cx, handle, &janela, Some(tabela));
        let vista = vista_entre(cx, handle, &janela);
        let pk = cx.read(|cx| janela.read(cx).abas[0].read(cx).comparable_copy(cx)).map(|c| c.pk);
        assert_eq!(pk, Some(vec!["id".to_string()]), "a grade conhece a chave primária");

        cx.update_window(handle, |_, _, cx| vista.update(cx, |v, cx| v.escolher(0, cx))).unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| vista.read(cx).chave.clone()), vec!["id".to_string()]);
        let contagens =
            cx.read(|cx| vista.read(cx).comparacao.as_ref().map(|c| c.contagens)).expect("comparou sem alternar_chave");
        assert_eq!((contagens.iguais, contagens.alteradas, contagens.removidas, contagens.novas), (1, 1, 1, 1));
    }

    #[gpui_kit::test]
    fn chave_repetida_mostra_o_motivo_do_nucleo_e_nao_compara(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        let repetida = conjunto(&["id", "nome"], &[&[Some("1"), Some("a")], &[Some("1"), Some("b")]]);
        let esperado = {
            let colunas = repetida.columns.clone();
            let linhas = repetida.rows.clone();
            let r = Resultado { colunas: &colunas, linhas: &linhas, truncado: false };
            comparar(&r, &r, &["id".to_string()]).unwrap_err().to_string()
        };
        cx.update_window(handle, |_, window, cx| {
            let [a, b] = janela.read(cx).abas.clone();
            a.update(cx, |t, cx| t.show_result_for_test(repetida, window, cx));
            b.update(cx, |t, cx| t.show_result_for_test(depois(), window, cx));
        })
        .unwrap();
        quadro(cx, handle);

        let vista = vista_entre(cx, handle, &janela);
        cx.update_window(handle, |_, _, cx| {
            vista.update(cx, |v, cx| {
                v.escolher(0, cx);
                v.alternar_chave("id", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| vista.read(cx).comparacao.is_none()), "chave repetida não compara");
        assert_eq!(cx.read(|cx| vista.read(cx).erro.as_ref().map(|e| e.to_string())), Some(esperado));
    }

    /// Conta as execuções que a aba anuncia (`TabEvent::Ran`): é assim que se vê se alguma SQL saiu.
    fn contar_execucoes(aba: &Entity<Tab>, contador: &Rc<Cell<usize>>, cx: &mut App) -> Subscription {
        let contador = contador.clone();
        cx.subscribe(aba, move |_, evento: &TabEvent, _| {
            if matches!(evento, TabEvent::Ran { .. }) {
                contador.set(contador.get() + 1);
            }
        })
    }

    #[gpui_kit::test]
    fn salvar_com_a_comparacao_aberta_so_rele_a_grade_ao_fechar(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        mostrar(cx, handle, &janela, None);
        let vista = vista_entre(cx, handle, &janela);
        let a = cx.read(|cx| janela.read(cx).abas[0].clone());
        let ran = Rc::new(Cell::new(0));
        let _contagem = cx.update_window(handle, |_, _, cx| contar_execucoes(&a, &ran, cx)).unwrap();
        cx.update_window(handle, |_, _, cx| {
            a.update(cx, |t, _| {
                t.attach_compare(vista.downgrade());
                t.definir_ultimo_sql_para_teste("SELECT 1");
            });
        })
        .unwrap();

        // o salvar termina com a comparação na tela: a releitura espera e nada sai atrás do diálogo
        cx.update_window(handle, |_, window, cx| {
            a.update(cx, |t, cx| t.execute_again(window, cx));
            assert!(a.read(cx).releitura_pendente_para_teste(), "a releitura ficou pendente");
        })
        .unwrap();
        quadro(cx, handle);
        assert_eq!(ran.get(), 0, "nenhuma consulta saiu com o diálogo aberto");
        assert!(cx.read(|cx| a.read(cx).resultado_em_grade_para_teste()), "a grade continua a mesma");

        // fechar solta a aba e roda a releitura uma vez; o segundo fechamento (o on_close) não repete
        cx.update_window(handle, |_, window, cx| {
            vista.update(cx, |v, cx| {
                v.soltar(window, cx);
                v.soltar(window, cx);
            });
        })
        .unwrap();
        quadro(cx, handle);
        assert_eq!(ran.get(), 1, "a releitura roda uma vez, ao fechar");
        assert!(!cx.read(|cx| a.read(cx).releitura_pendente_para_teste()), "a releitura saiu da fila");
        assert!(!cx.read(|cx| a.read(cx).comparing()), "a aba está livre");
    }

    #[gpui_kit::test]
    fn com_a_comparacao_aberta_nenhum_caminho_manda_sql(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        mostrar(cx, handle, &janela, None);
        let vista = vista_entre(cx, handle, &janela);
        let a = cx.read(|cx| janela.read(cx).abas[0].clone());
        let ran = Rc::new(Cell::new(0));
        let _contagem = cx.update_window(handle, |_, _, cx| contar_execucoes(&a, &ran, cx)).unwrap();
        cx.update_window(handle, |_, _, cx| a.update(cx, |t, _| t.attach_compare(vista.downgrade()))).unwrap();

        // cada caminho que manda SQL é chamado direto, sem a conferência de `run`
        cx.update_window(handle, |_, window, cx| {
            a.update(cx, |t, cx| t.executar_por_todos_os_caminhos_para_teste("SELECT 1", window, cx));
        })
        .unwrap();
        quadro(cx, handle);
        assert_eq!(ran.get(), 0, "execute_prepared, script, start e start_script recusam");
        assert!(cx.read(|cx| a.read(cx).resultado_em_grade_para_teste()), "a grade continua a mesma");
    }

    #[gpui_kit::test]
    fn trocar_lados_inverte_antes_e_depois_e_a_comparacao_acompanha(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        let tres = conjunto(&["id"], &[&[Some("1")], &[Some("2")], &[Some("3")]]);
        let cinco = conjunto(&["id"], &[&[Some("1")], &[Some("2")], &[Some("3")], &[Some("4")], &[Some("5")]]);
        cx.update_window(handle, |_, window, cx| {
            let [a, b] = janela.read(cx).abas.clone();
            a.update(cx, |t, cx| t.show_result_for_test(tres, window, cx));
            b.update(cx, |t, cx| t.show_result_for_test(cinco, window, cx));
        })
        .unwrap();
        quadro(cx, handle);

        // esta aba (3 linhas) é mais nova que a outra (5 linhas): a outra é o "antes"
        let vista = vista_com_datas(cx, handle, &janela, 2000, 1000);
        cx.update_window(handle, |_, _, cx| {
            vista.update(cx, |v, cx| {
                v.escolher(0, cx);
                v.alternar_chave("id", cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let ordem = |cx: &App| {
            let v = vista.read(cx);
            let (antes, depois) = v.copias_na_ordem();
            (antes.map(|c| c.quando), depois.map(|c| c.quando))
        };
        assert_eq!(cx.read(ordem), (Some(1000), Some(2000)), "a mais antiga é o antes");
        let c = cx.read(|cx| vista.read(cx).comparacao.clone()).expect("comparação pronta");
        assert_eq!((c.contagens.removidas, c.contagens.novas), (2, 0), "o antes tem 4 e 5 a mais");
        assert_eq!(c.antes.rows.len(), 5);

        // o botão aparece com a comparação e inverte os lados pela tela
        janela.update(cx, |j, cx| {
            j.vista = Some(vista.clone());
            cx.notify();
        });
        quadro(cx, handle);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("diff-lados", cx);
        })
        .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.read(ordem), (Some(2000), Some(1000)), "trocados os lados, a atual é o antes");
        let c = cx.read(|cx| vista.read(cx).comparacao.clone()).expect("comparação continua");
        assert_eq!((c.contagens.removidas, c.contagens.novas), (0, 2), "as que sobram agora são novas");
        assert_eq!(c.antes.rows.len(), 3, "o resultado da aba atual virou o antes");
        // "Copiar diferenças" copia o texto já na ordem nova
        cx.update_window(handle, |_, _, cx| vista.update(cx, |v, cx| v.copiar(cx))).unwrap();
        let copiado = cx.read(|cx| cx.read_from_clipboard()).and_then(|item| item.text()).unwrap_or_default();
        assert!(copiado.contains("Iguais: 3 · alteradas: 0 · removidas: 0 · novas: 2"), "{copiado}");
    }

    #[gpui_kit::test]
    fn o_botao_comparar_so_aparece_com_resultado_comparavel(cx: &mut TestAppContext) {
        let (handle, janela) = abrir_janela(cx);
        // a grade sintética (a da medição de rolagem) não vem do servidor: não tem o que comparar
        cx.update_window(handle, |_, window, cx| {
            let a = janela.read(cx).abas[0].clone();
            a.update(cx, |t, cx| t.show_synthetic(3, 2, window, cx));
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("compare").is_none(), "a grade sintética não oferece Comparar");
        })
        .unwrap();

        // com um resultado do servidor (colunas e linhas), o botão aparece
        mostrar(cx, handle, &janela, None);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("compare").is_some(), "a grade com colunas oferece Comparar");
        })
        .unwrap();
    }
}
