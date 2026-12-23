//! Regras da comparação de resultados que não dependem da tela: a chave que já vem marcada, as
//! colunas que dá para escolher, o filtro por tipo, o aviso de resultado cortado e as linhas que a
//! lista mostra. A view só usa estas funções; os testes ficam aqui.

use mygui_core::result_diff::{Diferenca, Lado, LinhaDiff};

/// Filtro da lista: todas as diferenças ou um tipo só.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filtro {
    Todas,
    Novas,
    Removidas,
    Alteradas,
    Indeterminadas,
}

impl Filtro {
    pub const TODOS: [Filtro; 5] =
        [Filtro::Todas, Filtro::Novas, Filtro::Removidas, Filtro::Alteradas, Filtro::Indeterminadas];

    pub fn rotulo(self) -> &'static str {
        match self {
            Filtro::Todas => "Todas",
            Filtro::Novas => "Novas",
            Filtro::Removidas => "Removidas",
            Filtro::Alteradas => "Alteradas",
            Filtro::Indeterminadas => "Indeterminadas",
        }
    }

    pub fn aceita(self, linha: &LinhaDiff) -> bool {
        match self {
            Filtro::Todas => true,
            Filtro::Novas => matches!(linha, LinhaDiff::Nova { .. }),
            Filtro::Removidas => matches!(linha, LinhaDiff::Removida { .. }),
            Filtro::Alteradas => matches!(linha, LinhaDiff::Alterada { .. }),
            Filtro::Indeterminadas => matches!(linha, LinhaDiff::Indeterminada { .. }),
        }
    }
}

/// Quantas linhas de cada tipo. Calculado uma vez por comparação: contar percorre tudo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contagens {
    pub iguais: usize,
    pub novas: usize,
    pub removidas: usize,
    pub alteradas: usize,
    pub indeterminadas: usize,
}

impl Contagens {
    pub fn de(d: &Diferenca) -> Self {
        Contagens {
            iguais: d.iguais,
            novas: d.novas(),
            removidas: d.removidas(),
            alteradas: d.alteradas(),
            indeterminadas: d.indeterminadas(),
        }
    }

    /// Quantas diferenças o filtro mostra (as iguais não entram em nenhum filtro).
    pub fn do_filtro(&self, filtro: Filtro) -> usize {
        match filtro {
            Filtro::Todas => self.novas + self.removidas + self.alteradas + self.indeterminadas,
            Filtro::Novas => self.novas,
            Filtro::Removidas => self.removidas,
            Filtro::Alteradas => self.alteradas,
            Filtro::Indeterminadas => self.indeterminadas,
        }
    }
}

/// Uma linha da lista: um lado de uma diferença. Uma alterada tem duas (antes e depois), as demais
/// têm uma. `linha` indexa `Diferenca::linhas`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Visivel {
    pub linha: usize,
    pub lado: Lado,
}

/// As linhas da lista para o filtro, na ordem da comparação.
pub fn visiveis(d: &Diferenca, filtro: Filtro) -> Vec<Visivel> {
    let mut saida = Vec::new();
    for (i, linha) in d.linhas.iter().enumerate() {
        if !filtro.aceita(linha) {
            continue;
        }
        match linha {
            LinhaDiff::Removida { .. } => saida.push(Visivel { linha: i, lado: Lado::Antes }),
            LinhaDiff::Nova { .. } => saida.push(Visivel { linha: i, lado: Lado::Depois }),
            LinhaDiff::Alterada { .. } => {
                saida.push(Visivel { linha: i, lado: Lado::Antes });
                saida.push(Visivel { linha: i, lado: Lado::Depois });
            }
            LinhaDiff::Indeterminada { lado, .. } => saida.push(Visivel { linha: i, lado: *lado }),
        }
    }
    saida
}

/// Colunas que os dois resultados têm, pelo nome, na ordem do antes e sem repetir. É o que a tela
/// oferece como chave quando a grade não conhece a chave primária.
pub fn colunas_em_comum(antes: &[String], depois: &[String]) -> Vec<String> {
    let mut saida: Vec<String> = Vec::new();
    for nome in antes {
        if depois.contains(nome) && !saida.contains(nome) {
            saida.push(nome.clone());
        }
    }
    saida
}

/// A chave que já vem marcada: a chave primária que a grade conhece. Vale quando as abas conhecem a
/// mesma chave (ou só uma delas conhece) e cada coluna dela existe uma única vez nos dois resultados.
/// Chaves primárias diferentes não marcam nada.
pub fn chave_inicial(pk_antes: &[String], pk_depois: &[String], antes: &[String], depois: &[String]) -> Vec<String> {
    let pk: &[String] = match (pk_antes.is_empty(), pk_depois.is_empty()) {
        (true, true) => return Vec::new(),
        (false, true) => pk_antes,
        (true, false) => pk_depois,
        (false, false) if mesmo_conjunto(pk_antes, pk_depois) => pk_antes,
        (false, false) => return Vec::new(),
    };
    let marcavel = pk.iter().all(|nome| vezes(antes, nome) == 1 && vezes(depois, nome) == 1);
    if marcavel { pk.to_vec() } else { Vec::new() }
}

fn vezes(colunas: &[String], nome: &str) -> usize {
    colunas.iter().filter(|c| c.as_str() == nome).count()
}

fn mesmo_conjunto(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|nome| b.contains(nome))
}

/// Aviso no lugar da comparação quando nenhuma coluna de chave está escolhida.
pub fn sem_chave(chave: &[String]) -> Option<&'static str> {
    chave.is_empty().then_some("Escolha ao menos uma coluna de chave: sem ela não dá para casar as linhas.")
}

/// Aviso em destaque quando um resultado veio cortado (limite de linhas ou páginas ainda por buscar).
/// Uma linha que só existe do outro lado não pode virar "nova" ou "removida" com certeza: ela aparece
/// como indeterminada.
pub fn aviso_corte(antes_cortado: bool, depois_cortado: bool) -> Option<String> {
    let mut partes = Vec::new();
    if antes_cortado {
        partes.push(
            "O resultado ANTES está incompleto (limite de linhas ou páginas por buscar). Uma linha só no depois \
             pode ser uma linha não carregada: ela aparece como indeterminada, não como nova.",
        );
    }
    if depois_cortado {
        partes.push(
            "O resultado DEPOIS está incompleto (limite de linhas ou páginas por buscar). \"Removida\" pode ser só \
             uma linha não carregada: uma linha só no antes aparece como indeterminada, não como removida.",
        );
    }
    (!partes.is_empty()).then(|| partes.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_core::result_diff::{Resultado, comparar};

    fn nomes(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    type Linhas = Vec<Vec<Option<String>>>;

    fn tabela(v: &[&[Option<&str>]]) -> Linhas {
        v.iter().map(|l| l.iter().map(|c| c.map(str::to_string)).collect()).collect()
    }

    /// Uma removida (id 3), uma nova (id 4), uma alterada (id 2) e uma igual (id 1).
    fn diferenca() -> Diferenca {
        let c = nomes(&["id", "nome"]);
        let a = tabela(&[&[Some("1"), Some("a")], &[Some("2"), Some("b")], &[Some("3"), Some("c")]]);
        let b = tabela(&[&[Some("1"), Some("a")], &[Some("2"), Some("B")], &[Some("4"), Some("d")]]);
        let antes = Resultado { colunas: &c, linhas: &a, truncado: false };
        let depois = Resultado { colunas: &c, linhas: &b, truncado: false };
        comparar(&antes, &depois, &nomes(&["id"])).unwrap()
    }

    #[test]
    fn filtro_aceita_so_o_seu_tipo() {
        let d = diferenca();
        let de = |f: Filtro| d.linhas.iter().filter(|l| f.aceita(l)).count();
        assert_eq!(de(Filtro::Todas), 3);
        assert_eq!(de(Filtro::Novas), 1);
        assert_eq!(de(Filtro::Removidas), 1);
        assert_eq!(de(Filtro::Alteradas), 1);
        assert_eq!(de(Filtro::Indeterminadas), 0);
    }

    #[test]
    fn contagens_batem_com_o_filtro() {
        let c = Contagens::de(&diferenca());
        assert_eq!((c.iguais, c.novas, c.removidas, c.alteradas, c.indeterminadas), (1, 1, 1, 1, 0));
        assert_eq!(c.do_filtro(Filtro::Todas), 3);
        assert_eq!(c.do_filtro(Filtro::Alteradas), 1);
        assert_eq!(c.do_filtro(Filtro::Indeterminadas), 0);
    }

    #[test]
    fn visiveis_mostra_as_duas_pontas_da_alterada() {
        let d = diferenca();
        let todas = visiveis(&d, Filtro::Todas);
        assert_eq!(todas.len(), 4, "removida, alterada (dois lados) e nova");
        let alterada: Vec<Visivel> = visiveis(&d, Filtro::Alteradas);
        assert_eq!(alterada.len(), 2);
        assert_eq!(alterada[0].linha, alterada[1].linha);
        assert_eq!((alterada[0].lado, alterada[1].lado), (Lado::Antes, Lado::Depois));
        assert_eq!(visiveis(&d, Filtro::Novas), vec![Visivel { linha: 2, lado: Lado::Depois }]);
    }

    #[test]
    fn indeterminada_some_no_lado_onde_existe() {
        let c = nomes(&["id"]);
        let a = tabela(&[&[Some("1")], &[Some("2")]]);
        let b = tabela(&[&[Some("1")]]);
        let depois = Resultado { colunas: &c, linhas: &b, truncado: true };
        let d = comparar(&Resultado { colunas: &c, linhas: &a, truncado: false }, &depois, &nomes(&["id"])).unwrap();
        assert_eq!(visiveis(&d, Filtro::Indeterminadas), vec![Visivel { linha: 0, lado: Lado::Antes }]);
        assert_eq!(Contagens::de(&d).do_filtro(Filtro::Indeterminadas), 1);
    }

    #[test]
    fn chave_inicial_vem_da_pk_so_quando_ela_casa_nos_dois_lados() {
        let c = nomes(&["id", "nome"]);
        let pk = nomes(&["id"]);
        let vazio: Vec<String> = Vec::new();
        assert_eq!(chave_inicial(&vazio, &vazio, &c, &c), Vec::<String>::new(), "sem pk conhecida");
        assert_eq!(chave_inicial(&pk, &vazio, &c, &c), pk, "só o antes conhece a pk");
        assert_eq!(chave_inicial(&vazio, &pk, &c, &c), pk, "só o depois conhece a pk");
        assert_eq!(chave_inicial(&pk, &pk, &c, &c), pk, "as duas conhecem a mesma");
        assert_eq!(chave_inicial(&pk, &nomes(&["nome"]), &c, &c), Vec::<String>::new(), "pks diferentes");
        assert_eq!(chave_inicial(&pk, &pk, &c, &nomes(&["nome"])), Vec::<String>::new(), "pk ausente do depois");
        assert_eq!(
            chave_inicial(&pk, &pk, &c, &nomes(&["id", "nome", "id"])),
            Vec::<String>::new(),
            "pk ambígua no depois"
        );
    }

    #[test]
    fn colunas_em_comum_seguem_o_antes_sem_repetir() {
        let antes = nomes(&["id", "nome", "so_antes", "nome"]);
        let depois = nomes(&["nome", "id", "so_depois"]);
        assert_eq!(colunas_em_comum(&antes, &depois), nomes(&["id", "nome"]));
    }

    #[test]
    fn sem_chave_avisa_so_quando_vazia() {
        assert!(sem_chave(&[]).is_some());
        assert!(sem_chave(&nomes(&["id"])).is_none());
    }

    #[test]
    fn aviso_de_corte_diz_o_lado_e_a_linha_nao_carregada() {
        assert_eq!(aviso_corte(false, false), None);
        let depois = aviso_corte(false, true).unwrap();
        assert!(depois.contains("DEPOIS") && depois.contains("não carregada") && depois.contains("Removida"));
        assert!(!depois.contains("ANTES"));
        let antes = aviso_corte(true, false).unwrap();
        assert!(antes.contains("ANTES") && antes.contains("não carregada"));
        let os_dois = aviso_corte(true, true).unwrap();
        assert!(os_dois.contains("ANTES") && os_dois.contains("DEPOIS"));
    }
}
