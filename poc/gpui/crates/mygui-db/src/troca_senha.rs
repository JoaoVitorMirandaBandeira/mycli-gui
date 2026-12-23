//! Troca de senha expirada (#288). O servidor recusa a entrada com `1862`, ou deixa uma sessão
//! restrita com `1820`, até a senha mudar. A troca abre uma conexão dedicada, que anuncia
//! `CLIENT_CAN_HANDLE_EXPIRED_PASSWORDS` só nela, roda um único comando de troca e fecha. Só muda a
//! senha do próprio usuário. Quem chama guarda a senha nova só depois do `Ok`.
use mysql::prelude::Queryable;

use crate::error::ER_NOT_VALID_PASSWORD;
use crate::{ConnInfo, DbError, DbResult};

/// Troca a senha de `info` (a atual, que o servidor recusou) por `nova`. Valida a senha antes de
/// conectar: sem senha válida, nem a conexão dedicada é aberta.
pub fn trocar_senha(info: &ConnInfo, nova: &str) -> DbResult<()> {
    if nova.is_empty() {
        return Err(DbError::TrocaSenha("Digite a senha nova.".into()));
    }
    sem_controle(nova)?;
    // o escape depende do `sql_mode`, que só dá para saber depois do login (o servidor manda no OK)
    let mut conn = info.connect_troca()?;
    let literal = literal_senha(nova, conn.no_backslash_escape())?;
    let sql = comando_troca(conn.is_mariadb(), &literal);
    // a partir do envio, uma queda deixa o resultado incerto; a recusa do servidor não aplicou nada
    match conn.query_drop(sql) {
        Ok(()) => Ok(()),
        Err(mysql::Error::MySqlError(e)) => Err(DbError::TrocaSenha(motivo_recusa(e.code))),
        Err(_) => Err(DbError::TrocaSenhaIncerta),
    }
}

/// O comando que troca a senha da própria conta. O MySQL aceita `ALTER USER USER()` numa sessão
/// restrita; no MariaDB usa-se `SET PASSWORD` (sem privilégio, só a própria conta).
fn comando_troca(mariadb: bool, literal: &str) -> String {
    if mariadb {
        format!("SET PASSWORD = PASSWORD({literal})")
    } else {
        format!("ALTER USER USER() IDENTIFIED BY {literal}")
    }
}

/// Literal de texto para a senha (#288): entre aspas simples, com `'` dobrado, que vale nos dois modos
/// de `sql_mode`. A barra invertida se dobra só quando o servidor a escapa, ou seja, sem
/// `NO_BACKSLASH_ESCAPES`. Caractere de controle (NUL incluso) é recusado: não há literal seguro para ele.
pub(crate) fn literal_senha(senha: &str, sem_escape_de_barra: bool) -> DbResult<String> {
    sem_controle(senha)?;
    let mut out = String::with_capacity(senha.len() + 2);
    out.push('\'');
    for c in senha.chars() {
        match c {
            '\'' => out.push_str("''"),
            '\\' if !sem_escape_de_barra => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('\'');
    Ok(out)
}

/// Caractere de controle (NUL incluso) não vai ao servidor: não há literal seguro para ele. A mensagem não cita a senha.
fn sem_controle(senha: &str) -> DbResult<()> {
    if senha.chars().any(char::is_control) {
        return Err(DbError::TrocaSenha(
            "A senha nova tem caractere de controle, que o my-gui não envia ao servidor.".into(),
        ));
    }
    Ok(())
}

/// O motivo da recusa para o usuário. O texto do servidor não entra: ele pode citar trecho do SQL
/// (`1064`), e a senha está nesse SQL. Só a política tem mensagem própria; o resto leva o código.
fn motivo_recusa(codigo: u16) -> String {
    if codigo == ER_NOT_VALID_PASSWORD {
        "A senha nova não atende à política de senhas do servidor. Escolha outra.".into()
    } else {
        format!(
            "O servidor recusou a troca de senha (erro {codigo}). Confira a política de senhas do servidor (tamanho, complexidade e senhas anteriores) e tente outra."
        )
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::session::Session;

    /// Senha sintética: nenhum teste pode deixá-la aparecer em erro, texto ou `Debug`.
    const SENHA: &str = "senha-sintetica-288";

    #[test]
    fn literal_dobra_aspas_nos_dois_modos() {
        for sem in [false, true] {
            assert_eq!(literal_senha("a'b", sem).unwrap(), "'a''b'");
            assert_eq!(literal_senha("", sem).unwrap(), "''");
        }
    }

    #[test]
    fn barra_invertida_dobra_so_quando_o_servidor_escapa() {
        assert_eq!(literal_senha("a\\b", false).unwrap(), "'a\\\\b'");
        assert_eq!(literal_senha("a\\b", true).unwrap(), "'a\\b'");
        // `\'` nos dois modos: o valor que chega ao servidor é `\'` (o `'` vira `''`)
        assert_eq!(literal_senha("\\'", false).unwrap(), "'\\\\'''");
        assert_eq!(literal_senha("\\'", true).unwrap(), "'\\'''");
        // acento e outros caracteres passam como estão
        assert_eq!(literal_senha("açúcar 1%", false).unwrap(), "'açúcar 1%'");
    }

    #[test]
    fn controle_e_nul_nao_viram_literal() {
        for ruim in ["a\0b", "a\nb", "a\rb", "a\u{1a}b"] {
            let err = literal_senha(ruim, false).unwrap_err();
            assert!(matches!(err, DbError::TrocaSenha(_)), "{ruim:?}");
            assert!(!err.to_string().contains(ruim), "a mensagem não pode citar a senha: {err}");
        }
    }

    #[test]
    fn comando_por_servidor() {
        assert_eq!(comando_troca(false, "'x'"), "ALTER USER USER() IDENTIFIED BY 'x'");
        assert_eq!(comando_troca(true, "'x'"), "SET PASSWORD = PASSWORD('x')");
    }

    #[test]
    fn motivo_da_recusa_nao_traz_texto_do_servidor() {
        let politica = motivo_recusa(ER_NOT_VALID_PASSWORD);
        assert!(politica.contains("política"), "{politica}");
        let outro = motivo_recusa(1064);
        assert!(outro.contains("1064") && !outro.contains("SQL"), "{outro}");
    }

    #[test]
    fn senha_invalida_nao_abre_conexao() {
        // porta sem servidor: se a validação não viesse antes, o erro seria de conexão
        let info = ConnInfo::from_url("mysql://root:x@127.0.0.1:1/").unwrap();
        let err = trocar_senha(&info, "").unwrap_err();
        assert!(matches!(err, DbError::TrocaSenha(ref m) if m == "Digite a senha nova."), "{err:?}");
        let err = trocar_senha(&info, "nova\0senha").unwrap_err();
        assert!(matches!(err, DbError::TrocaSenha(_)), "{err:?}");
        assert!(!err.to_string().contains('\0'), "a mensagem não pode repetir a senha: {err:?}");
    }

    fn write_packet(stream: &mut TcpStream, seq: u8, payload: &[u8]) -> io::Result<()> {
        let len = payload.len();
        let header = [(len & 0xff) as u8, ((len >> 8) & 0xff) as u8, ((len >> 16) & 0xff) as u8, seq];
        stream.write_all(&header)?;
        stream.write_all(payload)?;
        stream.flush()
    }

    fn read_packet(stream: &mut TcpStream) -> io::Result<(u8, Vec<u8>)> {
        let mut header = [0u8; 4];
        stream.read_exact(&mut header)?;
        let len = (header[0] as usize) | ((header[1] as usize) << 8) | ((header[2] as usize) << 16);
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload)?;
        Ok((header[3], payload))
    }

    fn lenenc_str(buf: &mut Vec<u8>, s: &[u8]) {
        buf.push(s.len() as u8);
        buf.extend_from_slice(s);
    }

    fn col_def_packet(name: &str) -> Vec<u8> {
        let mut p = Vec::new();
        for s in ["def", "", "", "", name, name] {
            lenenc_str(&mut p, s.as_bytes());
        }
        p.push(0x0c);
        p.extend_from_slice(&33u16.to_le_bytes());
        p.extend_from_slice(&255u32.to_le_bytes());
        p.push(0xfd);
        p.extend_from_slice(&0u16.to_le_bytes());
        p.push(0);
        p.extend_from_slice(&[0, 0]);
        p
    }

    fn eof_packet() -> Vec<u8> {
        vec![0xfe, 0x00, 0x00, 0x02, 0x00]
    }

    /// OK com o `status_flags` dado: `0x0200` é `NO_BACKSLASH_ESCAPES`.
    fn ok_packet(status: u16) -> Vec<u8> {
        vec![0x00, 0x00, 0x00, (status & 0xff) as u8, (status >> 8) as u8, 0x00, 0x00]
    }

    fn err_packet(code: u16, msg: &str) -> Vec<u8> {
        let mut p = vec![0xff];
        p.extend_from_slice(&code.to_le_bytes());
        p.push(b'#');
        p.extend_from_slice(b"HY000");
        p.extend_from_slice(msg.as_bytes());
        p
    }

    /// Handshake do servidor falso: anuncia `CLIENT_CAN_HANDLE_EXPIRED_PASSWORDS` (bit 22), para o
    /// teste ver quando o cliente o envia de fato. Devolve as flags que o cliente mandou.
    fn handshake(stream: &mut TcpStream, versao: &str) -> io::Result<u32> {
        let mut hs = vec![10];
        hs.extend_from_slice(versao.as_bytes());
        hs.push(0);
        hs.extend_from_slice(&7u32.to_le_bytes());
        hs.extend_from_slice(b"12345678");
        hs.push(0);
        // CLIENT_LONG_PASSWORD | CLIENT_CONNECT_WITH_DB | CLIENT_PROTOCOL_41 | CLIENT_TRANSACTIONS | CLIENT_SECURE_CONNECTION
        hs.extend_from_slice(&0xa209u16.to_le_bytes());
        hs.push(45);
        hs.extend_from_slice(&0x0002u16.to_le_bytes());
        // parte alta: CLIENT_PLUGIN_AUTH (0x80000) | CLIENT_CAN_HANDLE_EXPIRED_PASSWORDS (0x400000)
        hs.extend_from_slice(&0x0048u16.to_le_bytes());
        hs.push(21);
        hs.extend_from_slice(&[0u8; 10]);
        hs.extend_from_slice(b"123456789012\0");
        hs.extend_from_slice(b"mysql_native_password\0");
        write_packet(stream, 0, &hs)?;
        let (_, resp) = read_packet(stream)?;
        Ok(u32::from_le_bytes([resp[0], resp[1], resp[2], resp[3]]))
    }

    const CAPACIDADE: u32 = 0x0040_0000;

    /// Responde as duas consultas de preparo do driver (`@@max_allowed_packet` e `@@socket`).
    fn responde_preparo(stream: &mut TcpStream) -> io::Result<()> {
        for _ in 0..2 {
            let (_, cmd) = read_packet(stream)?;
            let sql = String::from_utf8_lossy(&cmd[1..]).into_owned();
            write_packet(stream, 1, &[1])?;
            if sql.contains("max_allowed_packet") {
                write_packet(stream, 2, &col_def_packet("@@max_allowed_packet"))?;
                write_packet(stream, 3, &eof_packet())?;
                let mut row = Vec::new();
                lenenc_str(&mut row, b"16777216");
                write_packet(stream, 4, &row)?;
            } else {
                write_packet(stream, 2, &col_def_packet("@@socket"))?;
                write_packet(stream, 3, &eof_packet())?;
                write_packet(stream, 4, &[0x00])?;
            }
            write_packet(stream, 5, &eof_packet())?;
        }
        Ok(())
    }

    fn info_do_teste(port: u16) -> ConnInfo {
        ConnInfo::from_url(&format!("mysql://root:{SENHA}@127.0.0.1:{port}/")).unwrap()
    }

    /// Lê até o cliente fechar (EOF ou COM_QUIT), sem assumir o que vem depois.
    fn drena(stream: &mut TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        while read_packet(stream).is_ok() {}
    }

    #[test]
    fn capacidade_so_vai_na_conexao_da_troca() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            // conexão normal: sem a capacidade, com as consultas de preparo
            let (mut s, _) = listener.accept().unwrap();
            let normal = handshake(&mut s, "8.4.0-mock").unwrap();
            write_packet(&mut s, 2, &ok_packet(0x0002)).unwrap();
            responde_preparo(&mut s).unwrap();
            drena(&mut s);
            // conexão da troca: com a capacidade, e o primeiro comando já é a troca (sem `SELECT`)
            let (mut s, _) = listener.accept().unwrap();
            let troca = handshake(&mut s, "8.4.0-mock").unwrap();
            write_packet(&mut s, 2, &ok_packet(0x0202)).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            let sql = String::from_utf8_lossy(&cmd[1..]).into_owned();
            write_packet(&mut s, 1, &ok_packet(0x0202)).unwrap();
            drena(&mut s);
            (normal, troca, sql)
        });
        let info = info_do_teste(port);
        let session = Session::connect(&info).unwrap();
        drop(session);
        trocar_senha(&info, "nova'x\\y").unwrap();
        let (normal, troca, sql) = server.join().unwrap();
        assert_eq!(normal & CAPACIDADE, 0, "a conexão normal não anuncia a capacidade");
        assert_ne!(troca & CAPACIDADE, 0, "a conexão da troca anuncia a capacidade");
        // o servidor disse `NO_BACKSLASH_ESCAPES` no OK do login: a barra vai como está
        assert_eq!(sql, "ALTER USER USER() IDENTIFIED BY 'nova''x\\y'");
    }

    #[test]
    fn expirada_no_login_abre_o_estado_certo() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            handshake(&mut s, "8.4.0-mock").unwrap();
            write_packet(&mut s, 2, &err_packet(1862, "Your password has expired.")).unwrap();
        });
        let err = Session::connect(&info_do_teste(port)).err().unwrap();
        server.join().unwrap();
        assert!(err.is_senha_expirada(), "{err:?}");
        assert!(!err.to_string().contains(SENHA));
        assert!(!format!("{err:?}").contains(SENHA));
    }

    #[test]
    fn primeira_consulta_1820_no_connect_abre_o_estado_certo() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            // MariaDB com `disconnect_on_expired_password=OFF`: o login passa e a 1ª consulta do driver é recusada
            let (mut s, _) = listener.accept().unwrap();
            handshake(&mut s, "5.5.5-10.11.6-MariaDB").unwrap();
            write_packet(&mut s, 2, &ok_packet(0x0002)).unwrap();
            let _ = read_packet(&mut s);
            write_packet(&mut s, 1, &err_packet(1820, "You must reset your password.")).unwrap();
            drena(&mut s);
        });
        let err = Session::connect(&info_do_teste(port)).err().unwrap();
        server.join().unwrap();
        assert!(err.is_senha_expirada(), "{err:?}");
    }

    #[test]
    fn consulta_1820_numa_sessao_aberta_vira_senha_expirada() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            handshake(&mut s, "8.4.0-mock").unwrap();
            write_packet(&mut s, 2, &ok_packet(0x0002)).unwrap();
            responde_preparo(&mut s).unwrap();
            let _ = read_packet(&mut s);
            write_packet(&mut s, 1, &err_packet(1820, "You must reset your password.")).unwrap();
            drena(&mut s);
        });
        let mut session = Session::connect(&info_do_teste(port)).unwrap();
        let err = session.query("SELECT 1", 10).unwrap_err();
        server.join().unwrap();
        assert!(err.is_senha_expirada(), "{err:?}");
    }

    /// Troca num servidor que anuncia `versao` no handshake; devolve o comando que chegou a ele.
    fn comando_enviado_a(versao: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            handshake(&mut s, versao).unwrap();
            write_packet(&mut s, 2, &ok_packet(0x0002)).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            let sql = String::from_utf8_lossy(&cmd[1..]).into_owned();
            write_packet(&mut s, 1, &ok_packet(0x0002)).unwrap();
            drena(&mut s);
            sql
        });
        trocar_senha(&info_do_teste(port), "nova-288").unwrap();
        server.join().unwrap()
    }

    #[test]
    fn mariadb_troca_com_set_password() {
        // MariaDB 10.x anuncia o prefixo `5.5.5-`; o 11.x pode não anunciar: o sabor sai do texto
        assert_eq!(comando_enviado_a("5.5.5-10.11.6-MariaDB"), "SET PASSWORD = PASSWORD('nova-288')");
        assert_eq!(comando_enviado_a("11.4.2-MariaDB"), "SET PASSWORD = PASSWORD('nova-288')");
        assert_eq!(comando_enviado_a("8.4.0-mock"), "ALTER USER USER() IDENTIFIED BY 'nova-288'");
    }

    #[test]
    fn recusa_de_politica_mostra_motivo_e_nao_vaza_a_senha() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let nova = "fraca-288";
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            handshake(&mut s, "8.4.0-mock").unwrap();
            write_packet(&mut s, 2, &ok_packet(0x0002)).unwrap();
            let _ = read_packet(&mut s).unwrap();
            // a mensagem do servidor cita o SQL, como o 1064 faria: nada disso pode chegar ao usuário
            let msg = format!("Your password does not satisfy the current policy requirements near '{nova}'");
            write_packet(&mut s, 1, &err_packet(ER_NOT_VALID_PASSWORD, &msg)).unwrap();
            drena(&mut s);
        });
        let err = trocar_senha(&info_do_teste(port), nova).unwrap_err();
        server.join().unwrap();
        let texto = err.to_string();
        assert!(texto.contains("política"), "{texto}");
        assert!(!texto.contains("Your password") && !texto.contains(nova), "{texto}");
        assert!(!format!("{err:?}").contains(nova), "{err:?}");
        assert!(!format!("{err:?}").contains(SENHA));
    }

    #[test]
    fn queda_depois_do_envio_e_incerta_e_nao_repete() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            handshake(&mut s, "8.4.0-mock").unwrap();
            write_packet(&mut s, 2, &ok_packet(0x0002)).unwrap();
            let _ = read_packet(&mut s).unwrap();
            // a queda acontece antes da resposta: o servidor não aplicou nem recusou nada que se saiba
            drop(s);
            thread::sleep(Duration::from_millis(200));
            listener.set_nonblocking(true).unwrap();
            // nenhuma segunda conexão: a troca não é repetida sozinha
            assert!(listener.accept().is_err(), "a troca foi repetida");
        });
        let err = trocar_senha(&info_do_teste(port), "nova-288").unwrap_err();
        server.join().unwrap();
        assert!(matches!(err, DbError::TrocaSenhaIncerta), "{err:?}");
        assert!(!err.to_string().contains("nova-288") && !format!("{err:?}").contains("nova-288"));
    }
}
