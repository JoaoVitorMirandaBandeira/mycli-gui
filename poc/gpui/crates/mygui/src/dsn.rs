//! Leitura segura da DSN inicial (`MYGUI_DSN` ou `--dsn-stdin`), removendo `MYGUI_DSN` do
//! ambiente antes de criar qualquer thread para não vazar a senha a processos filhos (#64).
use std::io::{self, BufRead};

/// Lê e remove `MYGUI_DSN` do ambiente do processo.
///
/// # Safety
/// Deve ser chamada apenas na thread principal, antes de iniciar qualquer outra thread.
#[allow(unsafe_code)]
pub unsafe fn take_env() -> Option<String> {
    let present = std::env::var_os("MYGUI_DSN").is_some();
    let value = std::env::var("MYGUI_DSN").ok();
    if present {
        // SAFETY: pré-condição garantida pelo chamador (processo ainda single-threaded).
        unsafe {
            std::env::remove_var("MYGUI_DSN");
        }
    }
    value
}

/// Lê a DSN da entrada padrão (uma linha), usada com `--dsn-stdin` para evitar expor a senha
/// tanto em `ps` quanto no ambiente inicial do processo.
pub fn read_from(mut reader: impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_from_trims_newline() {
        let mut cursor = io::Cursor::new("mysql://root:demo@127.0.0.1:3306/demo\r\n");
        assert_eq!(read_from(&mut cursor).unwrap(), "mysql://root:demo@127.0.0.1:3306/demo");
    }
}
