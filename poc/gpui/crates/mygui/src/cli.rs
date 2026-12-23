//! Linha de comando do `my-gui`: `--help`, `--version`, `--dsn-stdin`, `--new-instance`, `--mcp` e um alias
//! posicional que abre a conexão salva. Puro (sem GPUI) para ser testado sem abrir janela.
//! A URL de conexão nunca vem por argumento: o `ps` mostraria a senha (#21).

/// Saída de erro de uso (argumento inválido, alias inexistente, URL inválida).
pub const EXIT_USAGE: i32 = 2;
/// Falha em tempo de execução (por exemplo, a janela não abriu).
pub const EXIT_FAILURE: i32 = 1;

pub const HELP: &str = "\
my-gui — cliente MySQL nativo, leve e rápido

Uso: my-gui [OPÇÕES] [ALIAS]

Argumentos:
  ALIAS            abre a conexão salva com esse nome em ~/.myclirc ([alias_dsn])

Opções:
      --dsn-stdin     lê a URL mysql:// da entrada padrão (a senha não aparece no ps)
      --new-instance  não repassa para a janela já aberta: abre outra e assume o lugar de
                      instância principal (usado ao reabrir depois de atualizar)
      --mcp           sem janela: servidor MCP pela entrada/saída padrão, para o Claude Code ou
                      Claude Desktop consultar as conexões salvas (somente leitura, sem as de Produção;
                      open_in_my só abre uma aba no my-gui com o SQL, sem executar)
                      claude mcp add my-gui -- my-gui --mcp
  -h, --help          mostra esta ajuda e sai
  -V, --version       mostra a versão e sai

Ambiente:
  MYGUI_DSN        URL mysql:// da conexão (ignorada se houver ALIAS)

Com a janela já aberta, rodar de novo traz essa janela para frente (e abre uma aba no ALIAS).
Códigos de saída: 0 ok, 1 falha ao abrir a janela, 2 argumento ou conexão inválidos.
";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Args {
    pub alias: Option<String>,
    pub dsn_stdin: bool,
    pub new_instance: bool,
    /// Servidor MCP pela entrada/saída padrão, sem janela (#41).
    pub mcp: bool,
    /// Uso interno do servidor MCP (#41): processo filho que lê uma senha do cofre. Não aparece na ajuda.
    pub cofre_filho: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Run(Args),
    Help,
    Version,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    UnknownOption(String),
    ExtraArgument(String),
    /// `--dsn-stdin` e ALIAS ao mesmo tempo: dois destinos para a mesma janela.
    DsnAndAlias,
    /// `--mcp` com ALIAS ou `--dsn-stdin`: o servidor MCP usa as conexões salvas (menos as de Produção).
    McpWithConnection,
    /// `--cofre-filho` (uso interno) junto com qualquer outra opção ou argumento.
    CofreFilhoSozinho,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::UnknownOption(a) => write!(f, "opção desconhecida: {}", shown(a)),
            Error::ExtraArgument(a) => write!(f, "argumento a mais: {} (só um alias é aceito)", shown(a)),
            Error::DsnAndAlias => write!(f, "--dsn-stdin e ALIAS não podem ser usados juntos"),
            Error::McpWithConnection => write!(f, "--mcp usa as conexões salvas: não aceita ALIAS nem --dsn-stdin"),
            Error::CofreFilhoSozinho => write!(f, "--cofre-filho é uso interno e roda sozinho"),
        }
    }
}

impl std::error::Error for Error {}

/// Texto de um argumento para mensagens de erro: uma URL passada por engano não é repetida, porque
/// leva a senha junto.
pub fn shown(arg: &str) -> &str {
    if arg.contains("://") || arg.contains('@') { "«omitido: parece uma URL»" } else { arg }
}

/// `--help` e `--version` vencem qualquer outro argumento, mesmo que inválido depois deles.
pub fn parse<I, S>(args: I) -> Result<Parsed, Error>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = Args::default();
    let mut only_positional = false;
    let mut error = None;
    for arg in args {
        let arg = arg.as_ref();
        if only_positional || !arg.starts_with('-') || arg == "-" {
            if out.alias.is_some() {
                error.get_or_insert_with(|| Error::ExtraArgument(arg.to_string()));
            } else {
                out.alias = Some(arg.to_string());
            }
            continue;
        }
        match arg {
            "--" => only_positional = true,
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            "--dsn-stdin" => out.dsn_stdin = true,
            "--new-instance" => out.new_instance = true,
            "--mcp" => out.mcp = true,
            crate::mcp_cofre::FLAG => out.cofre_filho = true,
            other => _ = error.get_or_insert_with(|| Error::UnknownOption(other.to_string())),
        }
    }
    if let Some(e) = error {
        return Err(e);
    }
    if out.cofre_filho && (out.mcp || out.dsn_stdin || out.new_instance || out.alias.is_some()) {
        return Err(Error::CofreFilhoSozinho);
    }
    if out.mcp && (out.dsn_stdin || out.alias.is_some()) {
        return Err(Error::McpWithConnection);
    }
    if out.dsn_stdin && out.alias.is_some() {
        return Err(Error::DsnAndAlias);
    }
    Ok(Parsed::Run(out))
}

pub fn version_line() -> String {
    format!("my-gui {}", env!("CARGO_PKG_VERSION"))
}

/// Código de saída do processo depois que o laço de eventos termina.
pub fn exit_code(window_opened: bool) -> i32 {
    if window_opened { 0 } else { EXIT_FAILURE }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Parsed, Error> {
        parse(args.iter().copied())
    }

    #[test]
    fn no_args_opens_default() {
        assert_eq!(run(&[]), Ok(Parsed::Run(Args::default())));
    }

    #[test]
    fn positional_is_alias() {
        let Ok(Parsed::Run(a)) = run(&["prod"]) else { panic!("esperava Run") };
        assert_eq!(a.alias.as_deref(), Some("prod"));
    }

    #[test]
    fn help_and_version_win() {
        assert_eq!(run(&["--help"]), Ok(Parsed::Help));
        assert_eq!(run(&["-h"]), Ok(Parsed::Help));
        assert_eq!(run(&["-V"]), Ok(Parsed::Version));
        assert_eq!(run(&["--version"]), Ok(Parsed::Version));
        assert_eq!(run(&["--bogus", "a", "b", "--help"]), Ok(Parsed::Help));
    }

    #[test]
    fn flags_combine_with_alias() {
        let Ok(Parsed::Run(a)) = run(&["--new-instance", "prod"]) else { panic!("esperava Run") };
        assert!(a.new_instance && !a.dsn_stdin);
        assert_eq!(a.alias.as_deref(), Some("prod"));
        let Ok(Parsed::Run(a)) = run(&["--dsn-stdin"]) else { panic!("esperava Run") };
        assert!(a.dsn_stdin && a.alias.is_none());
    }

    #[test]
    fn unknown_option_and_extra_argument_are_errors() {
        assert_eq!(run(&["--dsn=mysql://x"]), Err(Error::UnknownOption("--dsn=mysql://x".into())));
        assert_eq!(run(&["a", "b"]), Err(Error::ExtraArgument("b".into())));
    }

    #[test]
    fn dsn_stdin_with_alias_is_an_error() {
        assert_eq!(run(&["--dsn-stdin", "prod"]), Err(Error::DsnAndAlias));
        assert_eq!(run(&["prod", "--dsn-stdin"]), Err(Error::DsnAndAlias));
    }

    #[test]
    fn mcp_runs_alone() {
        let Ok(Parsed::Run(a)) = run(&["--mcp"]) else { panic!("esperava Run") };
        assert!(a.mcp && a.alias.is_none());
        assert_eq!(run(&["--mcp", "prod"]), Err(Error::McpWithConnection));
        assert_eq!(run(&["--dsn-stdin", "--mcp"]), Err(Error::McpWithConnection));
    }

    #[test]
    fn cofre_filho_e_uso_interno_e_roda_sozinho() {
        let Ok(Parsed::Run(a)) = run(&["--cofre-filho"]) else { panic!("esperava Run") };
        assert!(a.cofre_filho && a.alias.is_none() && !a.mcp);
        assert_eq!(run(&["--cofre-filho", "prod"]), Err(Error::CofreFilhoSozinho));
        assert_eq!(run(&["--mcp", "--cofre-filho"]), Err(Error::CofreFilhoSozinho));
        assert_eq!(run(&["--cofre-filho", "--new-instance"]), Err(Error::CofreFilhoSozinho));
        // fora da ajuda
        assert!(!HELP.contains("cofre-filho"));
    }

    #[test]
    fn double_dash_allows_alias_starting_with_dash() {
        let Ok(Parsed::Run(a)) = run(&["--", "-estranho"]) else { panic!("esperava Run") };
        assert_eq!(a.alias.as_deref(), Some("-estranho"));
    }

    #[test]
    fn errors_never_echo_a_url_given_by_mistake() {
        let e = run(&["--dsn=mysql://u:segredo@h/"]).unwrap_err().to_string();
        assert!(!e.contains("segredo"), "{e}");
        let e = run(&["a", "mysql://u:segredo@h/"]).unwrap_err().to_string();
        assert!(!e.contains("segredo"), "{e}");
        assert_eq!(shown("prod"), "prod");
    }

    #[test]
    fn exit_code_is_nonzero_when_window_fails() {
        assert_eq!(exit_code(true), 0);
        assert_eq!(exit_code(false), EXIT_FAILURE);
        assert_ne!(EXIT_FAILURE, 0);
        assert_ne!(EXIT_USAGE, EXIT_FAILURE);
    }

    #[test]
    fn help_mentions_every_option() {
        for opt in ["--dsn-stdin", "--new-instance", "--mcp", "--help", "--version", "ALIAS", "MYGUI_DSN"] {
            assert!(HELP.contains(opt), "ajuda sem {opt}");
        }
    }
}
