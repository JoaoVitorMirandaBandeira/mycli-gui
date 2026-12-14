use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use super::{Progress, io_error, output_file};
use crate::{ConnInfo, DbError, DbResult, SslMode, tunnel};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Backup {
    Dump,
    Restore,
}

pub fn backup(info: &ConnInfo, database: &str, path: &Path, kind: Backup, progress: &Progress) -> DbResult<u64> {
    let private = tempfile::tempdir().map_err(io_error)?;
    let clients = match kind {
        Backup::Dump => ["mysqldump", "mariadb-dump"],
        Backup::Restore => ["mysql", "mariadb"],
    };
    let (program, maria) = find_client(clients, private.path(), progress)?;
    let (host, port) = match info.ssh_host.as_deref() {
        Some(ssh) if info.ssl_mode != SslMode::VerifyIdentity => {
            ("127.0.0.1", tunnel::local_port(ssh, &info.host, info.port)?)
        }
        Some(_) => {
            return Err(DbError::Edit(
                "O cliente externo não verifica o nome do servidor através do túnel SSH.".into(),
            ));
        }
        None => (info.host.as_str(), info.port),
    };
    let mut credentials = tempfile::NamedTempFile::new_in(private.path()).map_err(io_error)?;
    let password = info
        .password
        .as_deref()
        .ok_or_else(|| DbError::Edit("Conecte-se e informe a senha antes de continuar.".into()))?;
    writeln!(credentials, "[client]\npassword={}", option_value(password)).map_err(io_error)?;
    credentials.flush().map_err(io_error)?;
    let stderr = tempfile::tempfile().map_err(io_error)?;
    let mut command = command(program, private.path());
    command.arg(prefixed("--defaults-file=", credentials.path()));
    command.args([
        "--protocol=TCP".to_string(),
        format!("--host={host}"),
        format!("--port={port}"),
        format!("--user={}", info.user),
        "--default-character-set=utf8mb4".to_string(),
    ]);
    tls_arguments(&mut command, info, maria)?;
    command.stderr(stderr.try_clone().map_err(io_error)?);
    let status = match kind {
        Backup::Dump => {
            let file = output_file(path).map_err(io_error)?;
            command.args([
                "--single-transaction",
                "--quick",
                "--skip-lock-tables",
                "--hex-blob",
                "--routines",
                "--events",
            ]);
            if !maria {
                command.args(["--no-tablespaces", "--set-gtid-purged=OFF"]);
            }
            command.args(["--", database]).stdin(Stdio::null()).stdout(file.reopen().map_err(io_error)?);
            spawn(&mut command, progress)?;
            let status = wait(progress, || {
                if let Ok(meta) = file.as_file().metadata() {
                    progress.update(meta.len());
                }
            })?;
            if status.success() {
                progress.check()?;
                file.persist(path).map_err(io_error)?;
            }
            status
        }
        Backup::Restore => {
            let mut input = File::open(path).map_err(io_error)?;
            command.arg(format!("--database={database}")).arg("--connect-timeout=10");
            command
                .args(["--binary-mode", "--batch", "--skip-reconnect", "--local-infile=0"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null());
            let mut pipe = spawn(&mut command, progress)?.expect("stdin com pipe");
            let mut chunk = vec![0; 64 * 1024];
            let transfer = (|| -> DbResult<()> {
                let mut count = 0;
                loop {
                    progress.check()?;
                    let bytes = input.read(&mut chunk).map_err(io_error)?;
                    if bytes == 0 {
                        break;
                    }
                    pipe.write_all(&chunk[..bytes]).map_err(io_error)?;
                    count += bytes as u64;
                    progress.update(count);
                }
                Ok(())
            })();
            drop(pipe);
            let status = wait(progress, || {})?;
            if status.success() {
                transfer?;
            }
            status
        }
    };
    if !status.success() {
        let error = read_output(stderr)?;
        let error = if password.is_empty() { error } else { error.replace(password, "***") };
        return Err(DbError::Edit(format!("{program} terminou com {status}.\n{}", error.trim())));
    }
    Ok(progress.count())
}

fn command(program: &str, private: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_remove("MYSQL_PWD");
    command.env("MYSQL_TEST_LOGIN_FILE", private.join("empty-login"));
    command
}

fn find_client<'a>(clients: [&'a str; 2], private: &Path, progress: &Progress) -> DbResult<(&'a str, bool)> {
    for program in clients {
        let output = tempfile::tempfile().map_err(io_error)?;
        let mut command = command(program, private);
        command
            .args(["--no-defaults", "--version"])
            .stdin(Stdio::null())
            .stdout(output.try_clone().map_err(io_error)?)
            .stderr(Stdio::null());
        if spawn(&mut command, progress).is_ok() && wait(progress, || {})?.success() {
            return Ok((program, read_output(output)?.to_ascii_lowercase().contains("mariadb")));
        }
        progress.check()?;
    }
    Err(DbError::Edit(format!("Instale {} ou {} e adicione o executável ao PATH.", clients[0], clients[1])))
}

fn spawn(command: &mut Command, progress: &Progress) -> DbResult<Option<std::process::ChildStdin>> {
    let mut running = progress.child.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    progress.check()?;
    let mut child = command.spawn().map_err(io_error)?;
    let pipe = child.stdin.take();
    *running = Some(child);
    Ok(pipe)
}

fn wait(progress: &Progress, mut tick: impl FnMut()) -> DbResult<ExitStatus> {
    loop {
        progress.check()?;
        let status = {
            let mut running = progress.child.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let status = running.as_mut().ok_or(DbError::Cancelled)?.try_wait().map_err(io_error)?;
            if status.is_some() {
                running.take();
            }
            status
        };
        tick();
        if let Some(status) = status {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn read_output(mut file: File) -> DbResult<String> {
    use std::io::Seek as _;
    file.rewind().map_err(io_error)?;
    let mut bytes = Vec::new();
    file.take(32 * 1024).read_to_end(&mut bytes).map_err(io_error)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn prefixed(prefix: &str, path: &Path) -> std::ffi::OsString {
    let mut option = std::ffi::OsString::from(prefix);
    option.push(path);
    option
}

fn option_value(password: &str) -> String {
    format!(
        "\"{}\"",
        password
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
            .replace('\u{8}', "\\b")
    )
}

fn tls_arguments(command: &mut Command, info: &ConnInfo, maria: bool) -> DbResult<()> {
    if maria {
        match info.ssl_mode {
            SslMode::Disabled => command.arg("--skip-ssl"),
            SslMode::Preferred => command.arg("--ssl"),
            SslMode::VerifyIdentity => command.arg("--ssl").arg("--ssl-verify-server-cert"),
            SslMode::Required | SslMode::VerifyCa => {
                return Err(DbError::Edit("Este modo TLS exige o cliente MySQL para dump e restauração.".into()));
            }
        };
    } else {
        let mode = match info.ssl_mode {
            SslMode::Disabled => "DISABLED",
            SslMode::Preferred => "PREFERRED",
            SslMode::Required => "REQUIRED",
            SslMode::VerifyCa => "VERIFY_CA",
            SslMode::VerifyIdentity => "VERIFY_IDENTITY",
        };
        command.arg(format!("--ssl-mode={mode}"));
    }
    for (name, path) in [("--ssl-ca=", &info.ssl_ca), ("--ssl-cert=", &info.ssl_cert), ("--ssl-key=", &info.ssl_key)] {
        if let Some(path) = path {
            command.arg(prefixed(name, path));
        }
    }
    Ok(())
}
