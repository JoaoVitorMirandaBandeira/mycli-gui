//! Testes ponta a ponta de `sha256_password` (TLS, `allow_public_key_retrieval`, `server_key_path`,
//! MySQL 5.7 PKCS#1 v1.5 e MySQL 8.0+ OAEP, senha vazia, `.pem` inválido e mensagens de erro).
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use mygui_db::{ConnInfo, DbError, Session};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

struct Assets {
    dir: PathBuf,
    tls_cert: PathBuf,
    tls_key: PathBuf,
    rsa_priv: PathBuf,
    rsa_pub_pem: Vec<u8>,
    rsa_pub_path: PathBuf,
    invalid_pem_path: PathBuf,
}

fn assets() -> &'static Assets {
    static ASSETS: OnceLock<Assets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = std::env::temp_dir().join(format!("mygui-db-sha256-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("criar diretório temporário");

        let tls_key = dir.join("tls.key");
        let tls_cert = dir.join("tls.pem");
        run_openssl(
            &dir,
            &[
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=IP:127.0.0.1,DNS:localhost",
                "-keyout",
                tls_key.to_str().unwrap(),
                "-out",
                tls_cert.to_str().unwrap(),
            ],
        );

        let rsa_priv = dir.join("rsa_priv.pem");
        let rsa_pub_path = dir.join("rsa_pub.pem");
        run_openssl(
            &dir,
            &["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", rsa_priv.to_str().unwrap()],
        );
        run_openssl(
            &dir,
            &["rsa", "-pubout", "-in", rsa_priv.to_str().unwrap(), "-out", rsa_pub_path.to_str().unwrap()],
        );
        let rsa_pub_pem = std::fs::read(&rsa_pub_path).expect("ler chave pública PEM");

        let invalid_pem_path = dir.join("invalid.pem");
        std::fs::write(&invalid_pem_path, b"not-a-valid-pem").expect("gravar pem inválido");

        Assets { dir, tls_cert, tls_key, rsa_priv, rsa_pub_pem, rsa_pub_path, invalid_pem_path }
    })
}

fn run_openssl(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl").current_dir(dir).args(args).output().expect("executar openssl");
    assert!(out.status.success(), "openssl {:?} falhou: {}", args, String::from_utf8_lossy(&out.stderr));
}

fn tls_server_config() -> Arc<ServerConfig> {
    let a = assets();
    let certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut &*std::fs::read(&a.tls_cert).unwrap()).map(|c| c.unwrap()).collect();
    let key: PrivateKeyDer<'static> =
        rustls_pemfile::private_key(&mut &*std::fs::read(&a.tls_key).unwrap()).unwrap().unwrap();
    Arc::new(ServerConfig::builder().with_no_client_auth().with_single_cert(certs, key).unwrap())
}

fn rsa_decrypt_and_unxor(ciphertext: &[u8], nonce: &[u8], oaep: bool) -> Vec<u8> {
    let a = assets();
    let pad = if oaep { "rsa_padding_mode:oaep" } else { "rsa_padding_mode:pkcs1" };
    let mut child = Command::new("openssl")
        .current_dir(&a.dir)
        .args(["pkeyutl", "-decrypt", "-inkey", a.rsa_priv.to_str().unwrap(), "-pkeyopt", pad])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn openssl pkeyutl");
    child.stdin.take().unwrap().write_all(ciphertext).unwrap();
    let out = child.wait_with_output().expect("wait openssl pkeyutl");
    assert!(out.status.success(), "openssl decrypt falhou: {}", String::from_utf8_lossy(&out.stderr));
    let mut plain = out.stdout;
    for (i, b) in plain.iter_mut().enumerate() {
        *b ^= nonce[i % nonce.len()];
    }
    plain
}

#[derive(Clone, Copy)]
enum Mode {
    InitialHandshakeSha256,
    AuthSwitchToSha256,
}

#[derive(Clone)]
struct MockConfig {
    version: &'static str,
    mode: Mode,
    with_ssl: bool,
    expected_password: &'static str,
    oaep: bool,
}

const NONCE_1: [u8; 8] = *b"12345678";
const NONCE_2: [u8; 12] = *b"abcdefghijkl";
const SWITCH_NONCE: [u8; 20] = *b"0123456789abcdefghij";

fn handshake_packet(version: &str, initial_plugin: &str, with_ssl: bool) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.push(10); // protocol_version
    payload.extend_from_slice(version.as_bytes());
    payload.push(0);
    payload.extend_from_slice(&1u32.to_le_bytes()); // connection_id
    payload.extend_from_slice(&NONCE_1);
    payload.push(0);
    let cap_lo: u16 = 0x0200 | 0x8000 | if with_ssl { 0x0800 } else { 0 };
    payload.extend_from_slice(&cap_lo.to_le_bytes());
    payload.push(45); // utf8mb4
    payload.extend_from_slice(&0x0002u16.to_le_bytes());
    let cap_hi: u16 = 0x0008; // CLIENT_PLUGIN_AUTH
    payload.extend_from_slice(&cap_hi.to_le_bytes());
    payload.push(21);
    payload.extend_from_slice(&[0u8; 10]);
    payload.extend_from_slice(&NONCE_2);
    payload.push(0);
    payload.extend_from_slice(initial_plugin.as_bytes());
    payload.push(0);
    payload
}

fn read_packet<R: Read>(r: &mut R) -> std::io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 4];
    r.read_exact(&mut hdr)?;
    let len = (hdr[0] as usize) | ((hdr[1] as usize) << 8) | ((hdr[2] as usize) << 16);
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok((hdr[3], body))
}

fn write_packet<W: Write>(w: &mut W, seq: u8, payload: &[u8]) -> std::io::Result<()> {
    let len = payload.len();
    let hdr = [(len & 0xff) as u8, ((len >> 8) & 0xff) as u8, ((len >> 16) & 0xff) as u8, seq];
    w.write_all(&hdr)?;
    w.write_all(payload)?;
    w.flush()
}

fn write_ok<W: Write>(w: &mut W, seq: u8) -> std::io::Result<()> {
    write_packet(w, seq, &[0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00])
}

fn parse_handshake_response(body: &[u8]) -> (Vec<u8>, Option<String>) {
    let flags = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    let mut i = 32;
    while i < body.len() && body[i] != 0 {
        i += 1;
    }
    i += 1; // NUL após user
    let auth_len = body[i] as usize;
    i += 1;
    let auth_data = body[i..i + auth_len].to_vec();
    i += auth_len;
    if (flags & 0x0008) != 0 {
        while i < body.len() && body[i] != 0 {
            i += 1;
        }
        i += 1;
    }
    let plugin = if (flags & 0x0008_0000) != 0 && i < body.len() {
        let start = i;
        while i < body.len() && body[i] != 0 {
            i += 1;
        }
        Some(String::from_utf8_lossy(&body[start..i]).into_owned())
    } else {
        None
    };
    (auth_data, plugin)
}

fn serve_commands<S: Read + Write>(stream: &mut S) {
    while let Ok((seq, body)) = read_packet(stream) {
        match body.first().copied() {
            Some(0x01) => break, // COM_QUIT
            Some(0x03) => {
                let mut col = Vec::new();
                for s in ["def", "", "", "", "v", "v"] {
                    col.push(s.len() as u8);
                    col.extend_from_slice(s.as_bytes());
                }
                col.push(0x0c);
                col.extend_from_slice(&45u16.to_le_bytes());
                col.extend_from_slice(&255u32.to_le_bytes());
                col.push(0xfd);
                col.extend_from_slice(&0u16.to_le_bytes());
                col.push(0);
                col.extend_from_slice(&0u16.to_le_bytes());

                let eof = [0xfe, 0x00, 0x00, 0x02, 0x00];
                let sql = std::str::from_utf8(&body[1..]).unwrap_or("");
                if write_packet(stream, seq.wrapping_add(1), &[0x01]).is_err()
                    || write_packet(stream, seq.wrapping_add(2), &col).is_err()
                    || write_packet(stream, seq.wrapping_add(3), &eof).is_err()
                {
                    break;
                }
                let next_seq = if sql.contains("max_allowed_packet") {
                    if write_packet(stream, seq.wrapping_add(4), b"\x0867108864").is_err() {
                        break;
                    }
                    seq.wrapping_add(5)
                } else {
                    seq.wrapping_add(4)
                };
                if write_packet(stream, next_seq, &eof).is_err() {
                    break;
                }
            }
            _ => {
                if write_ok(stream, seq.wrapping_add(1)).is_err() {
                    break;
                }
            }
        }
    }
}

fn handle_sha256_auth<S: Read + Write>(
    stream: &mut S,
    seq: u8,
    body: &[u8],
    cfg: &MockConfig,
    encrypted: bool,
    requested_pubkey: &AtomicBool,
) {
    let (auth_data, plugin) = parse_handshake_response(body);
    let mut initial_nonce = Vec::from(NONCE_1);
    initial_nonce.extend_from_slice(&NONCE_2);

    let (client_data, active_nonce, mut next_seq) = match cfg.mode {
        Mode::InitialHandshakeSha256 if plugin.as_deref() == Some("sha256_password") => {
            (auth_data, initial_nonce, seq.wrapping_add(1))
        }
        Mode::InitialHandshakeSha256 | Mode::AuthSwitchToSha256 => {
            let mut sw = vec![0xfe];
            sw.extend_from_slice(b"sha256_password\0");
            sw.extend_from_slice(&SWITCH_NONCE);
            sw.push(0);
            if write_packet(stream, seq.wrapping_add(1), &sw).is_err() {
                return;
            }
            let Ok((s, resp)) = read_packet(stream) else { return };
            // Se o cliente abortou (ex.: allow_public_key_retrieval=false), Drop envia COM_QUIT (seq=0, [0x01]).
            if s == 0 && resp == [0x01] {
                return;
            }
            (resp, SWITCH_NONCE.to_vec(), s.wrapping_add(1))
        }
    };

    let mut expected_plain = cfg.expected_password.as_bytes().to_vec();
    expected_plain.push(0);

    if cfg.expected_password.is_empty() {
        assert_eq!(client_data, [0x00], "senha vazia deve enviar 0x00 sem pedir chave");
        assert!(!requested_pubkey.load(Ordering::SeqCst));
    } else if encrypted {
        assert_eq!(client_data, expected_plain, "com TLS a senha deve ir em texto puro terminada em NUL");
    } else {
        let ciphertext = if client_data == [0x01] {
            requested_pubkey.store(true, Ordering::SeqCst);
            let mut more = vec![0x01];
            more.extend_from_slice(&assets().rsa_pub_pem);
            if write_packet(stream, next_seq, &more).is_err() {
                return;
            }
            let Ok((s, enc_pkt)) = read_packet(stream) else { return };
            next_seq = s.wrapping_add(1);
            enc_pkt
        } else {
            client_data
        };
        let plain = rsa_decrypt_and_unxor(&ciphertext, &active_nonce, cfg.oaep);
        assert_eq!(plain, expected_plain, "senha descriptografada+unxor diverge da esperada");
    }

    if write_ok(stream, next_seq).is_err() {
        return;
    }
    serve_commands(stream);
}

fn spawn_mock(cfg: MockConfig) -> (u16, Arc<AtomicBool>, JoinHandle<()>) {
    spawn_mock_n(cfg, 1)
}

fn spawn_mock_n(cfg: MockConfig, accept_count: usize) -> (u16, Arc<AtomicBool>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let port = listener.local_addr().unwrap().port();
    let requested_pubkey = Arc::new(AtomicBool::new(false));
    let requested_srv = requested_pubkey.clone();

    let handle = thread::spawn(move || {
        for _ in 0..accept_count {
            let Ok((mut tcp, _)) = listener.accept() else { break };
            let _ = tcp.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let _ = tcp.set_write_timeout(Some(std::time::Duration::from_secs(5)));
            let init_plugin = match cfg.mode {
                Mode::InitialHandshakeSha256 => "sha256_password",
                Mode::AuthSwitchToSha256 => "mysql_native_password",
            };
            if write_packet(&mut tcp, 0, &handshake_packet(cfg.version, init_plugin, cfg.with_ssl)).is_err() {
                continue;
            }
            let Ok((seq, body)) = read_packet(&mut tcp) else { continue };
            // Se o cliente abortou antes de responder (ex.: TlsNotSupported), Drop envia COM_QUIT (seq=0, [0x01]).
            if seq == 0 && body == [0x01] {
                continue;
            }
            let wants_ssl =
                body.len() == 32 && (u32::from_le_bytes([body[0], body[1], body[2], body[3]]) & 0x0800) != 0;
            if cfg.with_ssl && wants_ssl {
                let conn = ServerConnection::new(tls_server_config()).unwrap();
                let mut stream = StreamOwned::new(conn, tcp);
                let Ok((s2, b2)) = read_packet(&mut stream) else { continue };
                if s2 == 0 && b2 == [0x01] {
                    continue;
                }
                handle_sha256_auth(&mut stream, s2, &b2, &cfg, true, &requested_srv);
            } else {
                handle_sha256_auth(&mut tcp, seq, &body, &cfg, false, &requested_srv);
            }
        }
    });

    (port, requested_pubkey, handle)
}

#[test]
fn sha256_password_via_auth_switch_com_tls_envia_texto_puro() {
    let (port, requested, h) = spawn_mock(MockConfig {
        version: "8.0.36-sha256",
        mode: Mode::AuthSwitchToSha256,
        with_ssl: true,
        expected_password: "minha-senha-secreta-com-mais-de-20-bytes",
        oaep: true,
    });
    let info = ConnInfo::from_url(&format!(
        "mysql://u:minha-senha-secreta-com-mais-de-20-bytes@127.0.0.1:{port}/?ssl_mode=required"
    ))
    .unwrap();
    let s = Session::connect(&info).expect("sha256_password com TLS deve conectar");
    assert_eq!(s.server_label(), "MySQL 8.0.36");
    assert!(!requested.load(Ordering::SeqCst));
    drop(s);
    h.join().unwrap();
}

#[test]
fn sha256_password_no_handshake_inicial_com_tls_conecta() {
    let (port, requested, h) = spawn_mock(MockConfig {
        version: "8.0.36-sha256",
        mode: Mode::InitialHandshakeSha256,
        with_ssl: true,
        expected_password: "segredo-tls",
        oaep: true,
    });
    let info = ConnInfo::from_url(&format!("mysql://u:segredo-tls@127.0.0.1:{port}/?ssl_mode=required")).unwrap();
    let s = Session::connect(&info).expect("sha256_password no handshake inicial com TLS deve conectar");
    assert_eq!(s.server_label(), "MySQL 8.0.36");
    assert!(!requested.load(Ordering::SeqCst));
    drop(s);
    h.join().unwrap();
}

#[test]
fn sha256_password_sem_tls_padrao_recusa_com_mensagem_clara() {
    let (port, requested, h) = spawn_mock(MockConfig {
        version: "8.0.36-sha256",
        mode: Mode::AuthSwitchToSha256,
        with_ssl: false,
        expected_password: "demo",
        oaep: true,
    });
    let info = ConnInfo::from_url(&format!("mysql://u:demo@127.0.0.1:{port}/")).unwrap();
    let err = Session::connect(&info).err().expect("sem TLS e sem allow_public_key_retrieval deve falhar");
    assert!(matches!(err, DbError::Sha256PasswordNeedsTlsOrPublicKey), "{err:?}");
    assert_eq!(
        err.to_string(),
        "O usuário usa sha256_password. Ative TLS ou a busca de chave pública, ou peça ao DBA para migrar o usuário para caching_sha2_password."
    );
    assert!(!requested.load(Ordering::SeqCst), "não deve pedir chave pública quando desligado");
    h.join().unwrap();
}

#[test]
fn sha256_password_via_auth_switch_sem_tls_com_allow_public_key_retrieval_e_senha_longa() {
    let long_pw = "senha-muito-longa-maior-que-20-bytes-para-repetir-nonce";
    let (port, requested, h) = spawn_mock(MockConfig {
        version: "8.0.36-sha256",
        mode: Mode::AuthSwitchToSha256,
        with_ssl: false,
        expected_password: long_pw,
        oaep: true,
    });
    let info =
        ConnInfo::from_url(&format!("mysql://u:{long_pw}@127.0.0.1:{port}/?allow_public_key_retrieval=true")).unwrap();
    let s = Session::connect(&info).expect("sha256_password com allow_public_key_retrieval=true deve conectar");
    assert_eq!(s.server_label(), "MySQL 8.0.36");
    assert!(requested.load(Ordering::SeqCst));
    drop(s);
    h.join().unwrap();
}

#[test]
fn sha256_password_no_handshake_inicial_sem_tls_com_allow_public_key_retrieval() {
    let (port, requested, h) = spawn_mock(MockConfig {
        version: "8.0.36-sha256",
        mode: Mode::InitialHandshakeSha256,
        with_ssl: false,
        expected_password: "senha-handshake-20bytes+",
        oaep: true,
    });
    let info = ConnInfo::from_url(&format!(
        "mysql://u:senha-handshake-20bytes%2B@127.0.0.1:{port}/?allow_public_key_retrieval=true"
    ))
    .unwrap();
    let s = Session::connect(&info).expect("handshake inicial sha256_password sem TLS deve conectar");
    assert_eq!(s.server_label(), "MySQL 8.0.36");
    assert!(requested.load(Ordering::SeqCst));
    drop(s);
    h.join().unwrap();
}

#[test]
fn sha256_password_mysql_5_7_usa_pkcs1_v1_5() {
    let (port, requested, h) = spawn_mock(MockConfig {
        version: "5.7.44-sha256",
        mode: Mode::AuthSwitchToSha256,
        with_ssl: false,
        expected_password: "senha-mysql-57-com-mais-de-vinte-bytes",
        oaep: false,
    });
    let info = ConnInfo::from_url(&format!(
        "mysql://u:senha-mysql-57-com-mais-de-vinte-bytes@127.0.0.1:{port}/?allow_public_key_retrieval=true"
    ))
    .unwrap();
    let s = Session::connect(&info).expect("MySQL 5.7 sha256_password deve usar PKCS#1 v1.5");
    assert_eq!(s.server_label(), "MySQL 5.7.44");
    assert!(requested.load(Ordering::SeqCst));
    drop(s);
    h.join().unwrap();
}

#[test]
fn sha256_password_com_server_key_path_nao_pede_chave_pela_rede() {
    let a = assets();
    let (port, requested, h) = spawn_mock(MockConfig {
        version: "8.0.36-sha256",
        mode: Mode::InitialHandshakeSha256,
        with_ssl: false,
        expected_password: "senha-com-arquivo-pem-local",
        oaep: true,
    });
    let info = ConnInfo::from_url(&format!(
        "mysql://u:senha-com-arquivo-pem-local@127.0.0.1:{port}/?server_key_path={}",
        a.rsa_pub_path.display()
    ))
    .unwrap();
    assert!(!info.allow_public_key_retrieval);
    let s = Session::connect(&info).expect("server_key_path deve autenticar sem pedir chave pela rede");
    assert_eq!(s.server_label(), "MySQL 8.0.36");
    assert!(!requested.load(Ordering::SeqCst), "com server_key_path não pode enviar 0x01");
    drop(s);
    h.join().unwrap();
}

#[test]
fn sha256_password_com_senha_vazia_envia_zero_sem_pedir_chave() {
    let (port, requested, h) = spawn_mock(MockConfig {
        version: "8.0.36-sha256",
        mode: Mode::AuthSwitchToSha256,
        with_ssl: false,
        expected_password: "",
        oaep: true,
    });
    let info = ConnInfo::from_url(&format!("mysql://root:@127.0.0.1:{port}/")).unwrap();
    let s = Session::connect(&info).expect("senha vazia em sha256_password deve conectar com 0x00");
    assert_eq!(s.server_label(), "MySQL 8.0.36");
    assert!(!requested.load(Ordering::SeqCst));
    drop(s);
    h.join().unwrap();
}

#[test]
fn sha256_password_com_pem_invalido_retorna_erro_sem_panic() {
    let a = assets();
    let (port, _, h) = spawn_mock(MockConfig {
        version: "8.0.36-sha256",
        mode: Mode::AuthSwitchToSha256,
        with_ssl: false,
        expected_password: "demo",
        oaep: true,
    });
    let info = ConnInfo::from_url(&format!(
        "mysql://u:demo@127.0.0.1:{port}/?server_key_path={}",
        a.invalid_pem_path.display()
    ))
    .unwrap();
    let err = Session::connect(&info).err().expect("PEM inválido deve retornar Err");
    assert!(!err.to_string().is_empty());
    h.join().unwrap();
}

#[test]
fn servidor_sem_tls_com_ssl_mode_required_retorna_mensagem_clara() {
    let (port, _, h) = spawn_mock(MockConfig {
        version: "8.0.36-no-tls",
        mode: Mode::AuthSwitchToSha256,
        with_ssl: false,
        expected_password: "demo",
        oaep: true,
    });
    let info = ConnInfo::from_url(&format!("mysql://u:demo@127.0.0.1:{port}/?ssl_mode=required")).unwrap();
    let err = Session::connect(&info).err().expect("required sem TLS no servidor deve falhar");
    assert!(matches!(err, DbError::TlsNotSupported), "{err:?}");
    assert_eq!(err.to_string(), "Este servidor não tem TLS habilitado. Use DISABLED.");
    h.join().unwrap();
}

#[test]
fn ssl_mode_preferred_em_servidor_sem_tls_com_sha256_password() {
    let (port, requested, h) = spawn_mock_n(
        MockConfig {
            version: "8.0.36-sha256",
            mode: Mode::AuthSwitchToSha256,
            with_ssl: false,
            expected_password: "demo",
            oaep: true,
        },
        2,
    );
    let info = ConnInfo::from_url(&format!(
        "mysql://u:demo@127.0.0.1:{port}/?ssl_mode=preferred&allow_public_key_retrieval=true"
    ))
    .unwrap();
    let s = Session::connect(&info).expect("preferred + allow_public_key_retrieval deve conectar após fallback");
    assert_eq!(s.server_label(), "MySQL 8.0.36");
    assert!(requested.load(Ordering::SeqCst));
    drop(s);
    h.join().unwrap();

    let (port, requested, h) = spawn_mock_n(
        MockConfig {
            version: "8.0.36-sha256",
            mode: Mode::AuthSwitchToSha256,
            with_ssl: false,
            expected_password: "demo",
            oaep: true,
        },
        2,
    );
    let info = ConnInfo::from_url(&format!("mysql://u:demo@127.0.0.1:{port}/?ssl_mode=preferred")).unwrap();
    let err = Session::connect(&info).err().expect("preferred sem allow_public_key_retrieval deve recusar");
    assert!(matches!(err, DbError::Sha256PasswordNeedsTlsOrPublicKey), "{err:?}");
    assert!(!requested.load(Ordering::SeqCst));
    h.join().unwrap();
}
