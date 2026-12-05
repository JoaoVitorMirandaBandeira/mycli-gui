//! Testes de TLS/SSL contra um servidor MySQL v10 local (sem precisar de Docker).
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use mygui_db::{ConnInfo, Session};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

struct TestCerts {
    ca_pem: PathBuf,
    selfsigned_pem: PathBuf,
    selfsigned_key: PathBuf,
    server_127_pem: PathBuf,
    server_127_key: PathBuf,
    server_other_pem: PathBuf,
    server_other_key: PathBuf,
    client_pem: PathBuf,
    client_key: PathBuf,
}

fn certs() -> &'static TestCerts {
    static CERTS: OnceLock<TestCerts> = OnceLock::new();
    CERTS.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = std::env::temp_dir().join(format!("mygui-db-tls-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("criar diretório temporário de certificados");

        let ca_key = dir.join("ca.key");
        let ca_pem = dir.join("ca.pem");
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
                "/CN=mygui-test-ca",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
                "-keyout",
                ca_key.to_str().unwrap(),
                "-out",
                ca_pem.to_str().unwrap(),
            ],
        );

        let selfsigned_key = dir.join("selfsigned.key");
        let selfsigned_pem = dir.join("selfsigned.pem");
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
                "/CN=MySQL_Server_Auto_Generated",
                "-keyout",
                selfsigned_key.to_str().unwrap(),
                "-out",
                selfsigned_pem.to_str().unwrap(),
            ],
        );

        let (server_127_pem, server_127_key) = sign_cert(
            &dir,
            &ca_pem,
            &ca_key,
            "server-127",
            "/CN=localhost",
            "subjectAltName=IP:127.0.0.1,DNS:localhost\nextendedKeyUsage=serverAuth\n",
        );

        let (server_other_pem, server_other_key) = sign_cert(
            &dir,
            &ca_pem,
            &ca_key,
            "server-other",
            "/CN=db.interno.exemplo",
            "subjectAltName=DNS:db.interno.exemplo\nextendedKeyUsage=serverAuth\n",
        );

        let (client_pem, client_key) =
            sign_cert(&dir, &ca_pem, &ca_key, "client", "/CN=mygui-client", "extendedKeyUsage=clientAuth\n");

        TestCerts {
            ca_pem,
            selfsigned_pem,
            selfsigned_key,
            server_127_pem,
            server_127_key,
            server_other_pem,
            server_other_key,
            client_pem,
            client_key,
        }
    })
}

fn sign_cert(dir: &Path, ca_pem: &Path, ca_key: &Path, name: &str, subj: &str, ext: &str) -> (PathBuf, PathBuf) {
    let key = dir.join(format!("{name}.key"));
    let csr = dir.join(format!("{name}.csr"));
    let pem = dir.join(format!("{name}.pem"));
    let ext_file = dir.join(format!("{name}.ext"));
    std::fs::write(&ext_file, ext).expect("gravar arquivo de extensões");

    run_openssl(
        dir,
        &[
            "req",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-subj",
            subj,
            "-keyout",
            key.to_str().unwrap(),
            "-out",
            csr.to_str().unwrap(),
        ],
    );
    run_openssl(
        dir,
        &[
            "x509",
            "-req",
            "-in",
            csr.to_str().unwrap(),
            "-CA",
            ca_pem.to_str().unwrap(),
            "-CAkey",
            ca_key.to_str().unwrap(),
            "-CAcreateserial",
            "-days",
            "1",
            "-extfile",
            ext_file.to_str().unwrap(),
            "-out",
            pem.to_str().unwrap(),
        ],
    );
    (pem, key)
}

fn run_openssl(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl").current_dir(dir).args(args).output().expect("executar openssl");
    assert!(out.status.success(), "openssl {:?} falhou: {}", args, String::from_utf8_lossy(&out.stderr));
}

fn load_certs(path: &Path) -> Vec<CertificateDer<'static>> {
    let data = std::fs::read(path).expect("ler certificado");
    rustls_pemfile::certs(&mut &*data).map(|c| c.expect("parse cert")).collect()
}

fn load_key(path: &Path) -> PrivateKeyDer<'static> {
    let data = std::fs::read(path).expect("ler chave privada");
    rustls_pemfile::private_key(&mut &*data).expect("parse key").expect("chave ausente")
}

fn server_config(cert_path: &Path, key_path: &Path, client_ca: Option<&Path>) -> Arc<ServerConfig> {
    let certs = load_certs(cert_path);
    let key = load_key(key_path);
    let builder = ServerConfig::builder();
    let cfg = match client_ca {
        Some(ca_path) => {
            let mut roots = RootCertStore::empty();
            for c in load_certs(ca_path) {
                roots.add(c).expect("adicionar CA de cliente");
            }
            let verifier =
                rustls::server::WebPkiClientVerifier::builder(Arc::new(roots)).build().expect("client verifier");
            builder.with_client_cert_verifier(verifier).with_single_cert(certs, key).expect("server config mTLS")
        }
        None => builder.with_no_client_auth().with_single_cert(certs, key).expect("server config"),
    };
    Arc::new(cfg)
}

fn handshake_v10_packet(with_ssl: bool) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.push(10); // protocol_version
    payload.extend_from_slice(b"8.4.0-test\0");
    payload.extend_from_slice(&1u32.to_le_bytes()); // connection_id
    payload.extend_from_slice(&[1u8; 8]); // scramble_1
    payload.push(0); // filler
    let cap_lo: u16 = 0x0200 | 0x8000 | if with_ssl { 0x0800 } else { 0 };
    payload.extend_from_slice(&cap_lo.to_le_bytes());
    payload.push(45); // utf8mb4
    payload.extend_from_slice(&0x0002u16.to_le_bytes()); // status_flags
    let cap_hi: u16 = 0x0008; // CLIENT_PLUGIN_AUTH
    payload.extend_from_slice(&cap_hi.to_le_bytes());
    payload.push(21); // auth_plugin_data_len
    payload.extend_from_slice(&[0u8; 10]); // reserved
    payload.extend_from_slice(&[2u8; 12]); // scramble_2
    payload.push(0); // scramble_2 NUL
    payload.extend_from_slice(b"mysql_native_password\0");

    let len = payload.len();
    let mut pkt = Vec::with_capacity(4 + len);
    pkt.push((len & 0xff) as u8);
    pkt.push(((len >> 8) & 0xff) as u8);
    pkt.push(((len >> 16) & 0xff) as u8);
    pkt.push(0); // seq = 0
    pkt.extend_from_slice(&payload);
    pkt
}

fn read_mysql_packet<R: Read>(r: &mut R) -> std::io::Result<(u8, Vec<u8>)> {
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

fn write_ok_packet<W: Write>(w: &mut W, seq: u8) -> std::io::Result<()> {
    write_packet(w, seq, &[0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00])
}

/// Responde comandos simples pós-autenticação (ex.: `SELECT @@socket` e `COM_QUIT`).
fn serve_commands<S: Read + Write>(stream: &mut S) {
    while let Ok((seq, body)) = read_mysql_packet(stream) {
        match body.first().copied() {
            Some(0x01) => break, // COM_QUIT
            Some(0x03) => {
                // COM_QUERY -> devolve 1 coluna e 0 linhas
                let mut col = Vec::new();
                for s in ["def", "", "", "", "v", "v"] {
                    col.push(s.len() as u8);
                    col.extend_from_slice(s.as_bytes());
                }
                col.push(0x0c); // length of fixed fields
                col.extend_from_slice(&45u16.to_le_bytes()); // charset utf8mb4
                col.extend_from_slice(&255u32.to_le_bytes()); // column length
                col.push(0xfd); // MYSQL_TYPE_VAR_STRING
                col.extend_from_slice(&0u16.to_le_bytes()); // flags
                col.push(0); // decimals
                col.extend_from_slice(&0u16.to_le_bytes()); // filler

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
                if write_ok_packet(stream, seq.wrapping_add(1)).is_err() {
                    break;
                }
            }
        }
    }
}

fn handle_client(mut tcp: TcpStream, tls: Option<Arc<ServerConfig>>, used_tls: &AtomicBool) {
    let _ = tcp.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let _ = tcp.set_write_timeout(Some(std::time::Duration::from_secs(5)));
    if tcp.write_all(&handshake_v10_packet(tls.is_some())).is_err() || tcp.flush().is_err() {
        return;
    }

    let Ok((seq, body)) = read_mysql_packet(&mut tcp) else { return };
    if let Some(cfg) = tls {
        // Se o cliente pediu SSLRequest (32 bytes, bit CLIENT_SSL = 0x0800), faz upgrade TLS.
        let wants_ssl = body.len() == 32 && (u32::from_le_bytes([body[0], body[1], body[2], body[3]]) & 0x0800) != 0;
        if wants_ssl {
            let Ok(conn) = ServerConnection::new(cfg) else { return };
            let mut stream = StreamOwned::new(conn, tcp);
            let Ok((resp_seq, _)) = read_mysql_packet(&mut stream) else { return };
            used_tls.store(true, Ordering::SeqCst);
            if write_ok_packet(&mut stream, resp_seq.wrapping_add(1)).is_err() {
                return;
            }
            serve_commands(&mut stream);
            return;
        }
    }
    if write_ok_packet(&mut tcp, seq.wrapping_add(1)).is_err() {
        return;
    }
    serve_commands(&mut tcp);
}

fn spawn_mock_mysql(accept_count: usize, tls: Option<Arc<ServerConfig>>) -> (u16, Arc<AtomicBool>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock mysql");
    let port = listener.local_addr().unwrap().port();
    let used_tls = Arc::new(AtomicBool::new(false));
    let used_tls_srv = used_tls.clone();
    let handle = thread::spawn(move || {
        for _ in 0..accept_count {
            let Ok((tcp, _)) = listener.accept() else { break };
            handle_client(tcp, tls.clone(), &used_tls_srv);
        }
    });
    (port, used_tls, handle)
}

#[test]
fn ssl_true_connects_to_self_signed_mysql_server() {
    let c = certs();
    let cfg = server_config(&c.selfsigned_pem, &c.selfsigned_key, None);
    let (port, used_tls, handle) = spawn_mock_mysql(1, Some(cfg));

    let info = ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl=true")).unwrap();
    let session = Session::connect(&info).expect("?ssl=true deveria conectar em certificado autoassinado");
    assert_eq!(session.server_label(), "MySQL 8.4.0");
    assert!(used_tls.load(Ordering::SeqCst), "?ssl=true precisa negociar TLS");
    drop(session);
    handle.join().unwrap();
}

#[test]
fn ssl_mode_required_fails_when_server_lacks_tls() {
    let (port, used_tls, handle) = spawn_mock_mysql(1, None);
    let info = ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=required")).unwrap();
    let err = Session::connect(&info).err().expect("required deveria falhar sem TLS no servidor");
    assert!(err.to_string().contains("secure connection") || err.to_string().contains("TLS"), "erro inesperado: {err}");
    assert!(!used_tls.load(Ordering::SeqCst));
    handle.join().unwrap();
}

#[test]
fn ssl_mode_preferred_uses_tls_or_falls_back() {
    // Servidor com TLS -> negocia TLS
    let c = certs();
    let cfg = server_config(&c.selfsigned_pem, &c.selfsigned_key, None);
    let (port, used_tls, handle) = spawn_mock_mysql(1, Some(cfg));
    let info = ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=preferred")).unwrap();
    let session = Session::connect(&info).expect("preferred deveria conectar com TLS quando disponível");
    assert!(used_tls.load(Ordering::SeqCst));
    drop(session);
    handle.join().unwrap();

    // Servidor sem TLS -> cai para texto claro
    let (port, used_tls, handle) = spawn_mock_mysql(2, None);
    let info = ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=preferred")).unwrap();
    let session = Session::connect(&info).expect("preferred deveria cair para conexão sem TLS");
    assert_eq!(session.server_label(), "MySQL 8.4.0");
    assert!(!used_tls.load(Ordering::SeqCst));
    drop(session);
    handle.join().unwrap();
}

#[test]
fn ssl_mode_disabled_skips_tls() {
    let c = certs();
    let cfg = server_config(&c.selfsigned_pem, &c.selfsigned_key, None);
    let (port, used_tls, handle) = spawn_mock_mysql(1, Some(cfg));
    let info = ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=disabled")).unwrap();
    let session = Session::connect(&info).expect("disabled deveria conectar sem TLS");
    assert_eq!(session.server_label(), "MySQL 8.4.0");
    assert!(!used_tls.load(Ordering::SeqCst), "disabled não deve negociar TLS");
    drop(session);
    handle.join().unwrap();
}

#[test]
fn ssl_mode_verify_ca_accepts_mismatched_host_and_rejects_untrusted_cert() {
    let c = certs();
    let ca = c.ca_pem.to_str().unwrap();

    // CA confiável + hostname diferente (cenário de túnel SSH em 127.0.0.1) -> deve aceitar
    let cfg = server_config(&c.server_other_pem, &c.server_other_key, None);
    let (port, used_tls, handle) = spawn_mock_mysql(1, Some(cfg));
    let info =
        ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=verify-ca&ssl_ca={ca}")).unwrap();
    let session = Session::connect(&info).expect("verify-ca deveria aceitar CA válida com outro hostname");
    assert_eq!(session.server_label(), "MySQL 8.4.0");
    assert!(used_tls.load(Ordering::SeqCst));
    drop(session);
    handle.join().unwrap();

    // Certificado autoassinado fora da CA -> deve recusar
    let cfg = server_config(&c.selfsigned_pem, &c.selfsigned_key, None);
    let (port, _, handle) = spawn_mock_mysql(1, Some(cfg));
    let info =
        ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=verify-ca&ssl_ca={ca}")).unwrap();
    assert!(Session::connect(&info).is_err(), "verify-ca deveria recusar certificado fora da CA");
    handle.join().unwrap();
}

#[test]
fn ssl_mode_verify_identity_checks_ca_and_hostname() {
    let c = certs();
    let ca = c.ca_pem.to_str().unwrap();

    // CA confiável + SAN IP:127.0.0.1 -> deve aceitar
    let cfg = server_config(&c.server_127_pem, &c.server_127_key, None);
    let (port, used_tls, handle) = spawn_mock_mysql(1, Some(cfg));
    let info =
        ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=verify-identity&ssl_ca={ca}"))
            .unwrap();
    let session = Session::connect(&info).expect("verify-identity deveria aceitar CA e SAN válidos");
    assert_eq!(session.server_label(), "MySQL 8.4.0");
    assert!(used_tls.load(Ordering::SeqCst));
    drop(session);
    handle.join().unwrap();

    // CA confiável + hostname errado -> deve recusar
    let cfg = server_config(&c.server_other_pem, &c.server_other_key, None);
    let (port, _, handle) = spawn_mock_mysql(1, Some(cfg));
    let info =
        ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=verify-identity&ssl_ca={ca}"))
            .unwrap();
    assert!(Session::connect(&info).is_err(), "verify-identity deveria recusar hostname divergente");
    handle.join().unwrap();
}

#[test]
fn ssl_mode_verify_ca_loads_system_ca_bundle_cleanly() {
    let c = certs();
    let cfg = server_config(&c.server_127_pem, &c.server_127_key, None);
    let (port, _, handle) = spawn_mock_mysql(1, Some(cfg));
    // Sem ssl_ca explícito: usa CAs do sistema + webpki_roots; não deve falhar ao carregar o bundle
    // do sistema e deve recusar o certificado da CA de teste por emissor desconhecido.
    let info = ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=verify-ca")).unwrap();
    let err = Session::connect(&info).err().expect("CA privada não instalada no sistema deve ser recusada");
    let msg = err.to_string();
    assert!(
        msg.contains("UnknownIssuer") || msg.contains("invalid peer certificate"),
        "esperado erro de verificação do certificado do servidor (não erro ao ler bundle do sistema): {msg}"
    );
    handle.join().unwrap();
}

#[test]
fn ssl_mtls_client_identity_works() {
    let c = certs();
    let ca = c.ca_pem.to_str().unwrap();
    let cert = c.client_pem.to_str().unwrap();
    let key = c.client_key.to_str().unwrap();

    let cfg = server_config(&c.server_127_pem, &c.server_127_key, Some(&c.ca_pem));
    let (port, used_tls, handle) = spawn_mock_mysql(1, Some(cfg.clone()));
    let info = ConnInfo::from_url(&format!(
        "mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=verify-identity&ssl_ca={ca}&ssl_cert={cert}&ssl_key={key}"
    ))
    .unwrap();
    let session = Session::connect(&info).expect("mTLS com ssl_cert e ssl_key deveria conectar");
    assert_eq!(session.server_label(), "MySQL 8.4.0");
    assert!(used_tls.load(Ordering::SeqCst));
    drop(session);
    handle.join().unwrap();

    // Sem certificado de cliente -> servidor mTLS recusa
    let (port, _, handle) = spawn_mock_mysql(1, Some(cfg));
    let info =
        ConnInfo::from_url(&format!("mysql://root:demo@127.0.0.1:{port}/demo?ssl_mode=verify-identity&ssl_ca={ca}"))
            .unwrap();
    assert!(Session::connect(&info).is_err(), "servidor mTLS deveria recusar cliente sem certificado");
    handle.join().unwrap();
}
