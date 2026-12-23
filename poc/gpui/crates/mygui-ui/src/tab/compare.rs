//! A ponte entre a aba e a comparação de resultados (#37): a cópia do resultado desta aba e o aviso de
//! que a comparação está aberta. Com ela na tela, a aba não executa (ver `Tab::run`).
use std::sync::Arc;

use gpui_kit::{App, Context, WeakEntity, Window};

use super::Tab;
use super::output::Output;
use crate::result_diff_view::{Copia, Origem, ResultDiffView};

impl Tab {
    /// Cópia do resultado em grade desta aba, para comparar. `None` se a aba não mostra uma grade
    /// (erro, plano, execução em andamento, grade sintética).
    pub(crate) fn comparable_copy(&self, cx: &App) -> Option<Copia> {
        let Output::Grid(g) = &self.output else { return None };
        let grid = g.table.read(cx).delegate();
        let set = grid.chart_result().filter(|set| !set.columns.is_empty())?.clone();
        // a chave primária que a grade conhece (posições do resultado, como na edição)
        let pk: Vec<String> = grid
            .edit()
            .editable
            .table
            .as_ref()
            .map(|t| t.keys.iter().filter_map(|(col, _)| set.columns.get(*col).cloned()).collect())
            .unwrap_or_default();
        let pendentes = grid.edit().pending();
        // grade paginada: as linhas ficam no arquivo do cursor, então a cópia guarda o arquivo e
        // o que já estava carregado (lido depois, em segundo plano)
        let (origem, cortado) = match grid.chart_pages() {
            Some(paginas) => {
                let cortado = set.truncated || paginas.incomplete;
                (Origem::Paginada { modelo: set, paginas: Arc::new(paginas) }, cortado)
            }
            None => {
                let cortado = set.truncated;
                (Origem::Pronta(set), cortado)
            }
        };
        Some(Copia {
            titulo: self.title.clone(),
            aba: None,
            conexao: g.origin.label(),
            banco: g.origin.db.clone().unwrap_or_default(),
            quando: g.quando,
            pk,
            pendentes,
            cortado,
            origem,
        })
    }

    /// A aba tem uma comparação aberta: enquanto ela estiver na tela, a aba não executa nada.
    pub(crate) fn comparing(&self) -> bool {
        self.compare.as_ref().is_some_and(|view| view.upgrade().is_some())
    }

    pub(crate) fn attach_compare(&mut self, view: WeakEntity<ResultDiffView>) {
        self.compare = Some(view);
    }

    /// A comparação saiu da tela: a aba volta a executar mesmo que a view ainda não tenha sido liberada.
    pub(crate) fn detach_compare(&mut self) {
        self.compare = None;
    }

    /// Roda a releitura que um salvar deixou pendente com a comparação aberta. Chamado depois que a
    /// comparação saiu da tela; sem pendência não faz nada, então é seguro chamar mais de uma vez.
    pub(crate) fn retomar_releitura(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.releitura_pendente) {
            self.execute_again(window, cx);
        }
    }
}

#[cfg(test)]
impl Tab {
    /// Mostra um resultado como se a consulta tivesse voltado do servidor (sem conexão).
    pub(crate) fn show_result_for_test(
        &mut self,
        set: mygui_db::ResultSet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_result_editable_for_test(set, None, window, cx);
    }

    /// Como `show_result_for_test`, com a tabela de onde o resultado veio (a grade conhece a chave primária).
    pub(crate) fn show_result_editable_for_test(
        &mut self,
        set: mygui_db::ResultSet,
        table: Option<mygui_db::edit::TableEdit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editable = super::runner::Editable { table, ..Default::default() };
        let answer = super::runner::Answer::Sets(vec![set], editable);
        self.show_with(Ok(answer), 0.0, window, cx);
    }

    /// A grade continua na tela e nada está rodando.
    pub(crate) fn resultado_em_grade_para_teste(&self) -> bool {
        matches!(self.output, Output::Grid(_)) && !self.is_running()
    }

    /// A releitura de um salvar ficou esperando a comparação fechar.
    pub(crate) fn releitura_pendente_para_teste(&self) -> bool {
        self.releitura_pendente
    }

    /// O último SQL que foi ao servidor (o que a releitura repete).
    pub(crate) fn definir_ultimo_sql_para_teste(&mut self, sql: &str) {
        self.last_raw = sql.to_string();
        self.last_source = sql.to_string();
    }

    /// Fixa quando a grade na tela chegou (a idade que a comparação mostra).
    pub(crate) fn definir_chegada_para_teste(&mut self, quando: u64) {
        if let Output::Grid(g) = &mut self.output {
            g.quando = quando;
        }
    }

    /// Chama, direto, cada caminho que manda SQL ao servidor (sem passar por `run`, que já confere a
    /// comparação). Com a comparação aberta, nenhum deve sair da grade.
    pub(crate) fn executar_por_todos_os_caminhos_para_teste(
        &mut self,
        sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::params::Prepared;
        self.execute_prepared(Prepared::plain(sql.to_string()), false, window, cx);
        self.execute_script_prepared(Prepared::plain(sql.to_string()), window, cx);
        self.start(Prepared::plain(sql.to_string()), false, window, cx);
        self.start_script(vec![Prepared::plain(sql.to_string())], window, cx);
    }
}
