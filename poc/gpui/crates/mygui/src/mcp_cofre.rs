//! Senha do cofre do sistema para o servidor MCP (#41). O `--mcp` não abre janela: quando uma
//! ferramenta vai conectar numa conexão sem senha no `~/.myclirc`, o pedido vai à thread principal,
//! que inicia o GPUI sem janela (`headless`) só no primeiro pedido e lê a senha com a mesma chave e as
//! mesmas regras da janela (`mygui_db::vault`). Nenhum modo do executável devolve senha: a senha só vai
//! para a ferramenta que a pediu.
//!
//! Cada leitura tem o limite `LIMITE`, e só uma por conexão por vez: com uma em curso (cofre trancado,
//! desbloqueio pendente), a chamada recusa sem abrir outro pedido. Resposta que chega depois do limite
//! é descartada. Quando a entrada do MCP fecha, a espera acaba e o processo sai. O servidor só lê:
//! nunca grava, troca nem apaga nada no cofre.
use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui_kit::App;
use mygui_db::vault;

use crate::cli::EXIT_FAILURE;

/// Tempo que o servidor MCP espera o cofre, desbloqueio incluso, antes de responder que não conseguiu.
/// Fica abaixo do que um cliente MCP costuma esperar por uma chamada de ferramenta (não confirmado).
pub const LIMITE: Duration = Duration::from_secs(20);
/// Intervalo em que a espera pelo cofre confere se a entrada do MCP fechou.
const FATIA: Duration = Duration::from_millis(50);

/// Por que o cofre não entregou a senha. "Não há senha guardada" não é falha: é `Ok(None)`.
#[derive(Debug, thiserror::Error)]
pub enum FalhaCofre {
    #[error("o cofre do sistema não respondeu a tempo (pode estar trancado)")]
    Demorou,
    #[error("{0}")]
    Indisponivel(String),
}

/// A entrada do cofre de uma conexão: o dono (`usuário@host:porta`) e a senha em bytes.
pub struct Guardada {
    pub dono: String,
    pub senha: Vec<u8>,
}

/// `Debug` nunca mostra a senha (ele pode parar num log ou numa mensagem de erro).
impl fmt::Debug for Guardada {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guardada").field("dono", &self.dono).field("senha", &"***").finish()
    }
}

/// Onde o servidor MCP lê as senhas guardadas: o GPUI da thread principal na prática, um cofre falso
/// nos testes. Só leitura. Quem chama já conferiu que a conexão é salva e não é de Produção.
pub trait Cofre {
    /// A senha guardada da conexão `alias`. `Ok(None)` quando não há nenhuma; `Err` quando o cofre
    /// não respondeu (trancado, desbloqueio cancelado, sem serviço de cofre, espera encerrada).
    fn ler(&mut self, alias: &str) -> Result<Option<Guardada>, FalhaCofre> {
        self.ler_chave(&vault::key(alias))
    }

    /// O que está guardado sob `chave` no cofre: a senha de uma conexão ou a frase de um destino SSH
    /// (#29). Quem chama confere o dono antes de usar.
    fn ler_chave(&mut self, chave: &str) -> Result<Option<Guardada>, FalhaCofre>;
}

/// Um pedido de leitura ao GPUI: a chave do cofre, até quando a resposta vale e onde ela vai.
pub struct Pedido {
    chave: String,
    prazo: Instant,
    resposta: mpsc::Sender<Result<Option<Guardada>, FalhaCofre>>,
    /// Enquanto o pedido existe, a conexão está "em curso" (um desbloqueio por vez).
    marca: Marca,
}

/// As leituras em curso, por chave do cofre. A marca sai no `Drop`, então a leitura volta a pedir
/// quando o GPUI termina (ou quando o pedido é descartado sem ser atendido).
struct Marca {
    em_curso: Arc<Mutex<HashSet<String>>>,
    chave: String,
}

impl Marca {
    /// A marca da chave, ou `None` se já há uma leitura dela em curso.
    fn pedir(em_curso: &Arc<Mutex<HashSet<String>>>, chave: &str) -> Option<Marca> {
        let nova = travar(em_curso).insert(chave.to_string());
        nova.then(|| Marca { em_curso: em_curso.clone(), chave: chave.to_string() })
    }
}

impl Drop for Marca {
    fn drop(&mut self) {
        travar(&self.em_curso).remove(&self.chave);
    }
}

/// O conjunto de leituras em curso, mesmo depois de um pânico em outra thread.
fn travar(em_curso: &Mutex<HashSet<String>>) -> MutexGuard<'_, HashSet<String>> {
    em_curso.lock().unwrap_or_else(|e| e.into_inner())
}

/// O cofre do servidor MCP: manda cada leitura ao GPUI da thread principal e espera a resposta por até
/// o limite. Não guarda senha: a resposta vai para quem pediu, e a que chega tarde é descartada.
pub struct Canal {
    pedidos: async_channel::Sender<Pedido>,
    em_curso: Arc<Mutex<HashSet<String>>>,
    /// Ligada quando a entrada do MCP acaba: a espera pelo cofre acaba junto.
    entrada_fechada: Arc<AtomicBool>,
    limite: Duration,
}

impl Canal {
    /// `pedidos` vai para a thread principal, que atende com o GPUI; `entrada_fechada` é ligada pela
    /// leitura da entrada do MCP quando ela acaba.
    pub fn new(pedidos: async_channel::Sender<Pedido>, entrada_fechada: Arc<AtomicBool>) -> Self {
        Canal { pedidos, em_curso: Arc::new(Mutex::new(HashSet::new())), entrada_fechada, limite: LIMITE }
    }

    /// O mesmo canal com outro limite (só os testes).
    #[cfg(test)]
    pub fn com_limite(mut self, limite: Duration) -> Self {
        self.limite = limite;
        self
    }
}

impl Cofre for Canal {
    fn ler_chave(&mut self, chave: &str) -> Result<Option<Guardada>, FalhaCofre> {
        if self.entrada_fechada.load(Ordering::SeqCst) {
            return Err(entrada_fechada());
        }
        // uma leitura por chave: com uma em curso, recusa sem abrir outro pedido de desbloqueio
        let Some(marca) = Marca::pedir(&self.em_curso, chave) else {
            return Err(FalhaCofre::Demorou);
        };
        let prazo = Instant::now() + self.limite;
        let (resposta, espera) = mpsc::channel();
        let pedido = Pedido { chave: chave.to_string(), prazo, resposta, marca };
        if self.pedidos.send_blocking(pedido).is_err() {
            return Err(FalhaCofre::Indisponivel("o cofre do sistema não está disponível neste processo".into()));
        }
        loop {
            match espera.recv_timeout(FATIA.min(prazo.saturating_duration_since(Instant::now()))) {
                Ok(resultado) => {
                    // chegou depois do limite: não se usa, e a senha cai aqui
                    if Instant::now() > prazo {
                        return Err(FalhaCofre::Demorou);
                    }
                    return resultado;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(FalhaCofre::Indisponivel("o cofre do sistema não respondeu".into()));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.entrada_fechada.load(Ordering::SeqCst) {
                        return Err(entrada_fechada());
                    }
                    if Instant::now() >= prazo {
                        // o `Receiver` cai com esta função: a resposta tardia não tem para onde ir
                        return Err(FalhaCofre::Demorou);
                    }
                }
            }
        }
    }
}

fn entrada_fechada() -> FalhaCofre {
    FalhaCofre::Indisponivel("a entrada do MCP foi fechada antes da leitura do cofre".into())
}

/// Espera, na thread principal, o primeiro pedido de senha e só então inicia o GPUI sem janela, que
/// atende os pedidos até o processo sair (o servidor chama `process::exit`). Sem pedido, o GPUI não
/// começa. Se o canal fecha antes disso, o servidor já caiu, e a função volta.
pub fn atender_no_gpui(pedidos: async_channel::Receiver<Pedido>) {
    let Ok(primeiro) = pedidos.recv_blocking() else {
        return;
    };
    gpui_kit::platform::headless().run(move |cx| {
        lancar(cx, primeiro);
        cx.spawn(async move |cx| {
            while let Ok(pedido) = pedidos.recv().await {
                cx.update(|cx| lancar(cx, pedido));
            }
            // o servidor caiu sem sair: sem ele não há o que atender, e o processo não pode ficar de pé
            mygui_db::tunnel::close_all();
            std::process::exit(EXIT_FAILURE);
        })
        .detach();
    });
}

/// Lança a leitura de um pedido numa tarefa própria: uma leitura presa (desbloqueio sem resposta) não
/// segura as outras conexões.
fn lancar(cx: &mut App, pedido: Pedido) {
    cx.spawn(async move |cx| {
        let Pedido { chave, prazo, resposta, marca } = pedido;
        // o pedido pode ter esperado na fila até o limite: então nem abre o cofre
        if Instant::now() >= prazo {
            return;
        }
        let lido = cx.update(|cx| cx.read_credentials(&chave)).await;
        let resultado = match lido {
            Ok(Some((dono, senha))) => Ok(Some(Guardada { dono, senha })),
            Ok(None) => Ok(None),
            Err(_) => Err(FalhaCofre::Indisponivel("o cofre do sistema recusou ou não respondeu".into())),
        };
        // a marca sai antes da resposta: quem recebe já pode pedir de novo
        drop(marca);
        // chegou depois do limite: descartada aqui, e a senha cai junto
        if Instant::now() > prazo {
            return;
        }
        // se quem pediu já desistiu, o resultado cai aqui
        _ = resposta.send(resultado);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    /// Um canal de pedidos com o limite dado. O `Receiver` faz o papel do GPUI.
    fn canal(limite: Duration) -> (Canal, async_channel::Receiver<Pedido>, Arc<AtomicBool>) {
        let (tx, rx) = async_channel::unbounded();
        let fechada = Arc::new(AtomicBool::new(false));
        (Canal::new(tx, fechada.clone()).com_limite(limite), rx, fechada)
    }

    /// Os pedidos que estão na fila. Cada um segura a marca da sua conexão enquanto existir.
    fn na_fila(rx: &async_channel::Receiver<Pedido>) -> Vec<Pedido> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    /// Uma resposta de sucesso, com dono e senha sintéticos.
    fn guardada(senha: &str) -> Result<Option<Guardada>, FalhaCofre> {
        Ok(Some(Guardada { dono: "root@h:3306".into(), senha: senha.as_bytes().to_vec() }))
    }

    /// Solta a marca e responde, como o GPUI faz.
    fn responder(pedido: Pedido, resultado: Result<Option<Guardada>, FalhaCofre>) -> bool {
        let Pedido { resposta, marca, .. } = pedido;
        drop(marca);
        resposta.send(resultado).is_ok()
    }

    #[test]
    fn a_resposta_a_tempo_chega_a_quem_pediu() {
        let (mut c, rx, _) = canal(LIMITE);
        let gpui = thread::spawn(move || {
            let pedido = rx.recv_blocking().unwrap();
            assert_eq!(pedido.chave, "my-gui://local");
            responder(pedido, guardada("s3nha-sintetica"));
        });
        let g = c.ler("local").unwrap().unwrap();
        assert_eq!((g.dono.as_str(), g.senha.as_slice()), ("root@h:3306", b"s3nha-sintetica".as_slice()));
        gpui.join().unwrap();
    }

    #[test]
    fn o_cofre_que_demora_responde_no_limite_e_nao_abre_outro_pedido() {
        let (mut c, rx, _) = canal(Duration::from_millis(200));
        let inicio = Instant::now();
        assert!(matches!(c.ler("local"), Err(FalhaCofre::Demorou)));
        assert!(inicio.elapsed() < Duration::from_secs(5), "não respeitou o limite");
        // o GPUI ainda não respondeu: a segunda chamada recusa, sem outro pedido de desbloqueio
        assert!(matches!(c.ler("local"), Err(FalhaCofre::Demorou)));
        assert_eq!(na_fila(&rx).len(), 1);
    }

    #[test]
    fn outra_conexao_nao_espera_pela_pendente() {
        let (mut c, rx, _) = canal(Duration::from_millis(200));
        let gpui = thread::spawn(move || {
            // o primeiro pedido segue sem resposta (fica segurado); o segundo é atendido
            let primeiro = rx.recv_blocking().unwrap();
            let segundo = rx.recv_blocking().unwrap();
            assert_eq!(segundo.chave, "my-gui://outra");
            responder(segundo, guardada("s3nha-outra"));
            primeiro
        });
        assert!(matches!(c.ler("local"), Err(FalhaCofre::Demorou)));
        let g = c.ler("outra").unwrap().unwrap();
        assert_eq!(g.senha, b"s3nha-outra");
        drop(gpui.join().unwrap());
    }

    #[test]
    fn resposta_depois_do_limite_e_descartada_e_a_conexao_pode_pedir_de_novo() {
        let (mut c, rx, _) = canal(Duration::from_millis(100));
        let (liberou_tx, liberou_rx) = mpsc::channel();
        let gpui = thread::spawn(move || {
            let pedido = rx.recv_blocking().unwrap();
            // responde só depois do limite: a espera já acabou e o `Receiver` caiu
            thread::sleep(Duration::from_millis(400));
            let entregue = responder(pedido, guardada("tardia"));
            liberou_tx.send(entregue).unwrap();
            let seguinte = rx.recv_blocking().unwrap();
            responder(seguinte, guardada("nova"));
        });
        assert!(matches!(c.ler("local"), Err(FalhaCofre::Demorou)));
        let entregue = liberou_rx.recv_timeout(Duration::from_secs(5)).expect("o GPUI não terminou");
        assert!(!entregue, "a resposta tardia chegou a quem já tinha desistido");
        // a conexão está livre de novo: a chamada seguinte pede e recebe a senha nova
        let g = c.ler("local").unwrap().unwrap();
        assert_eq!(g.senha, b"nova");
        gpui.join().unwrap();
    }

    #[test]
    fn entrada_fechada_nao_abre_pedido() {
        let (mut c, rx, fechada) = canal(LIMITE);
        fechada.store(true, Ordering::SeqCst);
        assert!(matches!(c.ler("local"), Err(FalhaCofre::Indisponivel(_))));
        assert!(na_fila(&rx).is_empty());
    }

    #[test]
    fn fechar_a_entrada_no_meio_da_espera_acorda_o_cofre() {
        let (mut c, rx, fechada) = canal(Duration::from_secs(10));
        let gpui = thread::spawn(move || {
            // o GPUI recebe e não responde; a entrada fecha logo depois
            let segurado = rx.recv_blocking().unwrap();
            thread::sleep(Duration::from_millis(100));
            fechada.store(true, Ordering::SeqCst);
            segurado
        });
        let inicio = Instant::now();
        let r = c.ler("local");
        assert!(matches!(r, Err(FalhaCofre::Indisponivel(_))), "{r:?}");
        assert!(inicio.elapsed() < Duration::from_secs(5), "a espera não acordou com a entrada fechada");
        drop(gpui.join().unwrap());
    }

    #[test]
    fn sem_gpui_a_falha_e_clara_e_a_conexao_fica_livre() {
        let (mut c, rx, _) = canal(LIMITE);
        drop(rx);
        for _ in 0..2 {
            assert!(matches!(c.ler("local"), Err(FalhaCofre::Indisponivel(_))));
        }
        assert!(travar(&c.em_curso).is_empty(), "a marca ficou presa");
    }

    #[test]
    fn guardada_nao_mostra_a_senha_no_debug() {
        let g = Guardada { dono: "root@h:3306".into(), senha: b"s3nha-sintetica".to_vec() };
        let texto = format!("{g:?}");
        assert!(texto.contains("root@h:3306") && !texto.contains("s3nha"), "{texto}");
    }
}

/// Um cofre falso para os testes do servidor (`mcp.rs`): conta as leituras, devolve a resposta dada e
/// pode executar algo antes de responder (por exemplo, mudar o `~/.myclirc` enquanto o cofre espera).
#[cfg(test)]
pub(crate) mod falso {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{Cofre, FalhaCofre, Guardada};

    pub(crate) struct Falso {
        pub leituras: Arc<AtomicUsize>,
        pub resposta: Resposta,
        /// Roda antes de responder, como se o usuário mudasse algo durante a espera pelo cofre.
        pub antes: Option<Box<dyn Fn()>>,
    }

    #[derive(Clone, Copy)]
    pub(crate) enum Resposta {
        Nada,
        Senha(&'static str, &'static str),
        Demorou,
        Falha,
    }

    impl Cofre for Falso {
        fn ler_chave(&mut self, _chave: &str) -> Result<Option<Guardada>, FalhaCofre> {
            self.leituras.fetch_add(1, Ordering::SeqCst);
            if let Some(antes) = &self.antes {
                antes();
            }
            match self.resposta {
                Resposta::Nada => Ok(None),
                Resposta::Senha(dono, senha) => {
                    Ok(Some(Guardada { dono: dono.into(), senha: senha.as_bytes().to_vec() }))
                }
                Resposta::Demorou => Err(FalhaCofre::Demorou),
                Resposta::Falha => Err(FalhaCofre::Indisponivel("o cofre do sistema recusou ou não respondeu".into())),
            }
        }
    }
}
