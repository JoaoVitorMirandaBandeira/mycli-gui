//! As abas de uma janela e qual está ativa. Regras puras, sem interface: cada aba é um item
//! próprio, e mudar um item não mexe nos outros.

/// Abas em ordem, com a ativa. A lista nunca fica vazia depois de `push`: a janela sempre
/// tem ao menos um editor, por isso `ativo` não tem caso sem aba.
#[derive(Debug, Clone)]
pub struct Abas<T> {
    itens: Vec<T>,
    ativa: usize,
}

impl<T> Default for Abas<T> {
    fn default() -> Self {
        Abas { itens: Vec::new(), ativa: 0 }
    }
}

impl<T> Abas<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn itens(&self) -> &[T] {
        &self.itens
    }

    pub fn len(&self) -> usize {
        self.itens.len()
    }

    pub fn is_empty(&self) -> bool {
        self.itens.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<&T> {
        self.itens.get(i)
    }

    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        self.itens.get_mut(i)
    }

    pub fn ativa(&self) -> usize {
        self.ativa
    }

    /// A aba ativa. Panica se a lista estiver vazia: a janela garante ao menos uma aba.
    pub fn ativo(&self) -> &T {
        &self.itens[self.ativa]
    }

    /// Abre uma aba no fim e a torna ativa. Devolve o índice dela.
    pub fn push(&mut self, item: T) -> usize {
        self.itens.push(item);
        self.ativa = self.itens.len() - 1;
        self.ativa
    }

    /// Torna `i` ativa; acima do fim, vai para a última.
    pub fn ativar(&mut self, i: usize) {
        self.ativa = i.min(self.itens.len().saturating_sub(1));
    }

    /// Fecha a aba `i` e devolve o item. Se a ativa sobrevive, continua a mesma aba. Se a ativa
    /// foi a fechada, ativa a que ficou no lugar dela (a próxima), ou a anterior se era a última.
    /// `None` se `i` não existe.
    pub fn remover(&mut self, i: usize) -> Option<T> {
        if i >= self.itens.len() {
            return None;
        }
        let item = self.itens.remove(i);
        let vazia = self.itens.is_empty();
        if self.ativa > i || self.ativa == self.itens.len() {
            self.ativa = self.ativa.saturating_sub(1);
        }
        if vazia {
            self.ativa = 0;
        }
        Some(item)
    }

    /// Ctrl+Tab (`passo` 1) e Ctrl+Shift+Tab (`passo` -1): anda pelas abas, dando a volta.
    pub fn ciclar(&mut self, passo: isize) {
        let n = self.itens.len() as isize;
        if n == 0 {
            return;
        }
        self.ativa = (self.ativa as isize + passo).rem_euclid(n) as usize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uma aba de teste: o nome e o destino (alias, banco) que a aba aponta.
    #[derive(Debug, Clone, PartialEq)]
    struct Aba {
        nome: &'static str,
        alias: String,
        db: String,
    }

    fn aba(nome: &'static str, alias: &str, db: &str) -> Aba {
        Aba { nome, alias: alias.into(), db: db.into() }
    }

    fn tres() -> Abas<Aba> {
        let mut abas = Abas::new();
        abas.push(aba("a", "local", "demo"));
        abas.push(aba("b", "local", "demo"));
        abas.push(aba("c", "homolog", "hml"));
        abas
    }

    #[test]
    fn aba_nova_fica_ativa() {
        let abas = tres();
        assert_eq!(abas.ativa(), 2);
        assert_eq!(abas.ativo().nome, "c");
    }

    #[test]
    fn trocar_destino_numa_aba_nao_muda_as_outras() {
        let mut abas = tres();
        abas.ativar(0);
        let a = abas.get_mut(abas.ativa()).unwrap();
        a.alias = "homolog".into();
        a.db = "hml".into();

        assert_eq!(abas.get(0), Some(&aba("a", "homolog", "hml")));
        assert_eq!(abas.get(1), Some(&aba("b", "local", "demo")));
        assert_eq!(abas.get(2), Some(&aba("c", "homolog", "hml")));
    }

    #[test]
    fn trocar_destino_numa_aba_inativa_so_muda_ela() {
        let mut abas = tres();
        // a ativa é a última; mexe na do meio, que não está ativa
        abas.get_mut(1).unwrap().db = "outro".into();

        assert_eq!(abas.ativa(), 2);
        assert_eq!(abas.get(0).unwrap().db, "demo");
        assert_eq!(abas.get(1).unwrap().db, "outro");
        assert_eq!(abas.get(2).unwrap().db, "hml");
    }

    #[test]
    fn trocar_a_aba_ativa_nao_altera_destinos() {
        let mut abas = tres();
        let antes = abas.itens().to_vec();
        abas.ativar(0);
        abas.ciclar(1);
        abas.ciclar(-1);
        assert_eq!(abas.itens(), antes.as_slice());
    }

    #[test]
    fn ativar_acima_do_fim_vai_para_a_ultima() {
        let mut abas = tres();
        abas.ativar(99);
        assert_eq!(abas.ativa(), 2);
        abas.ativar(0);
        assert_eq!(abas.ativo().nome, "a");
    }

    #[test]
    fn ciclar_da_a_volta_nos_dois_sentidos() {
        let mut abas = tres();
        abas.ativar(2);
        abas.ciclar(1);
        assert_eq!(abas.ativa(), 0);
        abas.ciclar(-1);
        assert_eq!(abas.ativa(), 2);
        abas.ciclar(-1);
        assert_eq!(abas.ativa(), 1);
    }

    #[test]
    fn ciclar_com_uma_aba_nao_sai_dela() {
        let mut abas = Abas::new();
        abas.push(aba("a", "", ""));
        abas.ciclar(1);
        assert_eq!(abas.ativa(), 0);
        abas.ciclar(-1);
        assert_eq!(abas.ativa(), 0);
    }

    #[test]
    fn fechar_aba_antes_da_ativa_mantem_a_mesma_aba_ativa() {
        let mut abas = tres();
        abas.ativar(1);
        assert_eq!(abas.remover(0).unwrap().nome, "a");
        assert_eq!(abas.ativo().nome, "b");
    }

    #[test]
    fn fechar_a_ativa_passa_para_a_proxima() {
        let mut abas = tres();
        abas.ativar(1);
        assert_eq!(abas.remover(1).unwrap().nome, "b");
        assert_eq!(abas.ativa(), 1);
        assert_eq!(abas.ativo().nome, "c");
    }

    #[test]
    fn fechar_a_primeira_ativa_fica_na_nova_primeira() {
        let mut abas = tres();
        abas.ativar(0);
        abas.remover(0);
        assert_eq!(abas.ativa(), 0);
        assert_eq!(abas.ativo().nome, "b");
    }

    #[test]
    fn fechar_a_ultima_ativa_passa_para_a_nova_ultima() {
        let mut abas = tres();
        abas.remover(2);
        assert_eq!(abas.ativa(), 1);
        assert_eq!(abas.ativo().nome, "b");
    }

    #[test]
    fn fechar_depois_da_ativa_nao_muda_a_ativa() {
        let mut abas = tres();
        abas.ativar(0);
        abas.remover(2);
        assert_eq!(abas.ativa(), 0);
        assert_eq!(abas.ativo().nome, "a");
    }

    #[test]
    fn fechar_indice_inexistente_nao_faz_nada() {
        let mut abas = tres();
        assert!(abas.remover(7).is_none());
        assert_eq!(abas.len(), 3);
    }

    #[test]
    fn fechar_a_ultima_aba_zera_a_ativa() {
        let mut abas = Abas::new();
        abas.push(aba("a", "", ""));
        abas.remover(0);
        assert!(abas.is_empty());
        assert_eq!(abas.ativa(), 0);
    }
}
