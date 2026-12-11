#!/usr/bin/env python3
"""my-gui 2.0.0, versão ponte (#47): migra a instalação da v1 para a v2 nativa.

Este arquivo é o `my-gui/server.py` do pacote `my-gui-2.0.0.tar.gz`, no formato que o atualizador
da v1 já entende. Depois do clique em "⬆ Atualizar", a v1 instala estes arquivos, sobe este
servidor e a janela recarrega nele. Então:

  1. baixa o pacote nativo da mesma release e confere o SHA-256 (nada é executado antes disso);
  2. guarda a v1 em ~/.local/share/my-gui-v1 (para `my --v1`);
  3. confere e normaliza ~/.config/my-gui/state.json (abas, SQL, histórico), com cópia da v1;
  4. instala o executável em ~/.local/bin/my-gui-v2 e ativa a v2 no comando `my`;
  5. troca o atalho .desktop (StartupWMClass `my-gui`), abre a v2 e espera ela ficar de pé.

Se qualquer passo falhar, ou a v2 não abrir, a v1 volta do backup que a própria v1 fez, com o
motivo na janela e em ~/.cache/my-gui/migration.log. O ~/.myclirc nunca é alterado.
Só biblioteca padrão: roda com `python3 -I`.
"""
import fcntl
import hashlib
import hmac
import http.server
import io
import json
import os
import platform
import re
import secrets
import shutil
import signal
import socket
import subprocess
import tempfile
import sys
import tarfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import webbrowser

REPO = 'JoaoVitorMirandaBandeira/mycli-gui'
# Inserida pelo empacotamento oficial, em hexadecimal (32 bytes Ed25519).
RELEASE_PUBLIC_KEY = ''
MAX_PACKAGE = 60_000_000
MAX_BINARY = 120_000_000
MAX_STATE = 8_000_000
MAX_HIST = 300
# quanto a v2 precisa ficar de pé depois de aberta para valer como "funcionou"
PROBE_SECONDS = 8.0
# quanto esperar o Chrome da v1 sair após SIGTERM antes de forçar SIGKILL
CLOSE_WAIT_SECONDS = 3.0
# quanto esperar após SIGKILL para confirmar que o processo saiu
CLOSE_KILL_WAIT = 1.0
# tempo máximo esperando o ping do _spawn_server da v1 ou a abertura da janela antes de migrar
HANDOFF_WAIT_SECONDS = 2.0
# depois de terminar (certo ou errado), quanto o servidor ainda espera a janela ler o resultado
LINGER_SECONDS = 20.0
# trava de segurança: nenhum servidor da ponte vive mais que isso
MAX_LIFETIME = 600.0
# arquivos que o atualizador da v1 instala (UPDATE_FILES do server.py da v1)
V1_FILES = ('bin/my', 'my-gui/server.py', 'my-gui/index.html', 'my-gui/my-gui.svg', 'my-gui/VERSION')

HTML_PATH = os.path.join(os.path.dirname(os.path.realpath(__file__)), 'index.html')
# carregados antes da migração começar: se houver rollback rápido, restore_v1_files() devolve
# o index.html da v1 no disco, mas esta página ainda precisa mostrar o motivo e redirecionar
_HTML_CACHE = None
_ICON_CACHE = None


def _load_assets():
    global _HTML_CACHE, _ICON_CACHE
    try:
        with open(HTML_PATH, encoding='utf-8') as f:
            _HTML_CACHE = f.read()
    except OSError:
        pass
    try:
        with open(os.path.join(P.share, 'my-gui.svg'), 'rb') as f:
            _ICON_CACHE = f.read()
    except OSError:
        pass


class Paths:
    """Todos os caminhos num lugar só (os testes montam uma instalação falsa num diretório)."""

    def __init__(self, home, share):
        self.home = home
        self.share = share
        self.conf = os.path.join(home, '.config', 'my-gui')
        self.state_json = os.path.join(self.conf, 'state.json')
        self.state_v1 = os.path.join(self.conf, 'state.v1.json')
        self.migrated = os.path.join(self.conf, 'migrated.json')
        self.v2_flag = os.path.join(self.conf, 'use-v2')
        self.chrome_profile = os.path.join(self.conf, 'chrome')
        self.cache = os.path.join(home, '.cache', 'my-gui')
        self.instance = os.path.join(self.cache, 'instance.json')
        self.log = os.path.join(self.cache, 'migration.log')
        self.lock = os.path.join(self.cache, 'migrate.lock')
        self.backup = os.path.join(share, 'backup')
        self.bin_dir = os.path.normpath(os.path.join(share, '..', '..', 'bin'))
        self.my = os.path.join(self.bin_dir, 'my')
        self.v2_bin = os.path.join(self.bin_dir, 'my-gui-v2')
        self.v1_dir = os.path.normpath(os.path.join(share, '..', 'my-gui-v1'))
        self.apps = os.path.normpath(os.path.join(share, '..', 'applications'))
        self.desktop = os.path.join(self.apps, 'my-gui.desktop')
        self.chrome_desktop = os.path.join(self.apps, 'chrome-127.0.0.1__-Default.desktop')
        self.desktop_saved = os.path.join(self.v1_dir, 'desktops')
        self.icon = os.path.normpath(os.path.join(share, '..', 'icons', 'hicolor', 'scalable', 'apps', 'my-gui.svg'))


P = Paths(os.path.expanduser('~'), os.path.dirname(HTML_PATH))


class MigrationError(Exception):
    pass


def version():
    try:
        v = open(os.path.join(P.share, 'VERSION'), encoding='utf-8').read().strip()
    except OSError:
        v = ''
    return v if re.fullmatch(r'\d{1,4}\.\d{1,4}\.\d{1,4}', v) else '0.0.0'


def log(msg):
    line = f'{time.strftime("%Y-%m-%d %H:%M:%S")} {msg}'
    print(line, file=sys.stderr, flush=True)
    try:
        os.makedirs(P.cache, exist_ok=True)
        with open(P.log, 'a', encoding='utf-8') as f:
            f.write(line + '\n')
    except OSError:
        pass


# ------------------------------------------------------------------ rede ---
def _host_ok(h):
    return h in ('github.com', 'api.github.com') or (h or '').endswith('.githubusercontent.com')


class _SafeRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        u = urllib.parse.urlparse(newurl)
        if u.scheme != 'https' or not _host_ok(u.hostname):
            raise urllib.error.URLError('redirecionamento para origem não confiável')
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def fetch(url, limit):
    """GET só de github.com por HTTPS, com limite de tamanho."""
    u = urllib.parse.urlparse(url)
    if u.scheme != 'https' or not _host_ok(u.hostname):
        raise MigrationError('origem do download não confiável')
    opener = urllib.request.build_opener(_SafeRedirect)
    req = urllib.request.Request(url, headers={'User-Agent': 'my-gui-bridge'})
    with opener.open(req, timeout=30) as r:
        data = r.read(limit + 1)
    if len(data) > limit:
        raise MigrationError('download grande demais')
    return data


def package_name(ver):
    return f'my-gui-v{ver}-linux-x86_64.tar.xz'


def package_url(ver):
    return f'https://github.com/{REPO}/releases/download/v{ver}/{package_name(ver)}'


def native_supported():
    return sys.platform.startswith('linux') and platform.machine() in ('x86_64', 'AMD64')


def verify_release_signature(checksum, signature):
    """Verifica a assinatura do manifesto antes de aceitar o hash do pacote."""
    if len(signature) != 128 or not re.fullmatch(rb'[0-9a-f]{128}', signature):
        raise MigrationError('a assinatura Ed25519 da v2 é inválida')
    try:
        with tempfile.TemporaryDirectory(prefix='mygui-verify-') as directory:
            pub, manifest, sig = (os.path.join(directory, name) for name in ('pub.der', 'sha256', 'sig'))
            # SubjectPublicKeyInfo para Ed25519 (RFC 8410).
            for path, data in (
                (pub, bytes.fromhex('302a300506032b6570032100' + RELEASE_PUBLIC_KEY)),
                (manifest, checksum),
                (sig, bytes.fromhex(signature.decode('ascii'))),
            ):
                with open(path, 'wb') as handle:
                    handle.write(data)
            verified = subprocess.run(
                ['openssl', 'pkeyutl', '-verify', '-pubin', '-keyform', 'DER', '-inkey', pub,
                 '-rawin', '-in', manifest, '-sigfile', sig],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10, check=False,
            )
    except (ValueError, OSError, subprocess.TimeoutExpired) as error:
        raise MigrationError('não consegui verificar a assinatura da v2 com OpenSSL') from error
    if verified.returncode:
        raise MigrationError('a assinatura da v2 não confere')


def download_binary(ver):
    """Baixa e autentica o manifesto antes de baixar o pacote nativo."""
    url = package_url(ver)
    try:
        checksum = fetch(url + '.sha256', 4096)
        if RELEASE_PUBLIC_KEY:
            verify_release_signature(checksum, fetch(url + '.sha256.sig', 256).strip())
        want = checksum.decode('ascii', 'replace').split()
        if len(want) != 2 or not re.fullmatch(r'[0-9a-f]{64}', want[0]) or want[1].lstrip('*') != package_name(ver):
            raise MigrationError('o arquivo .sha256 da v2 é inválido')
        blob = fetch(url, MAX_PACKAGE)
    except urllib.error.URLError as e:
        raise MigrationError(f'não consegui baixar a v2: {getattr(e, "reason", e)}') from e
    except OSError as e:
        raise MigrationError(f'não consegui baixar a v2: {e}') from e
    if not hmac.compare_digest(hashlib.sha256(blob).hexdigest(), want[0]):
        raise MigrationError('o SHA-256 do pacote da v2 não confere; nada foi instalado')
    return unpack_binary(blob, ver)


def unpack_binary(blob, ver):
    """Lê só `my-gui-vX/my-gui` do .tar.xz; nunca extrai nada em disco."""
    want = f'my-gui-v{ver}/my-gui'
    try:
        with tarfile.open(fileobj=io.BytesIO(blob), mode='r:xz') as tf:
            member = next((m for m in tf.getmembers() if m.name.lstrip('./') == want), None)
            if not member or not member.isfile() or member.size <= 0 or member.size > MAX_BINARY:
                raise MigrationError('o executável da v2 falta ou é inválido no pacote')
            f = tf.extractfile(member)
            data = f.read(MAX_BINARY + 1) if f else b''
    except (tarfile.TarError, EOFError, OSError) as e:
        raise MigrationError(f'pacote da v2 ilegível: {e}')
    if not data or len(data) > MAX_BINARY:
        raise MigrationError('o executável da v2 tem tamanho inválido')
    return data


# --------------------------------------------------------------- arquivos ---
def write_file(path, data, mode):
    """Grava de forma atômica: temporário + fsync + rename."""
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + '.new'
    with open(tmp, 'wb') as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.chmod(tmp, mode)
    os.replace(tmp, path)


def v1_targets():
    t = {'bin/my': (P.my, 0o755)}
    for n in V1_FILES[1:]:
        t[n] = (os.path.join(P.share, n.split('/', 1)[1]), 0o644)
    return t


def read_manifest():
    try:
        with open(os.path.join(P.backup, 'manifest.json'), encoding='utf-8') as f:
            man = json.load(f)
        return man if isinstance(man.get('existed'), list) else None
    except (OSError, ValueError, AttributeError):
        return None


def restore_v1_files():
    """Volta os 5 arquivos da v1 do backup que o atualizador da v1 deixou. Devolve a versão."""
    man = read_manifest()
    if man is None:
        raise MigrationError('não há backup da v1 para restaurar')
    for name, (path, mode) in v1_targets().items():
        if name in man['existed']:
            with open(os.path.join(P.backup, name), 'rb') as f:
                write_file(path, f.read(), mode)
        elif os.path.exists(path):
            os.remove(path)
    if os.path.isdir(os.path.dirname(P.icon)):
        write_file(P.icon, open(os.path.join(P.share, 'my-gui.svg'), 'rb').read(), 0o644)
    return str(man.get('version', ''))


def keep_v1():
    """Guarda a v1 em ~/.local/share/my-gui-v1 para `my --v1`.

    A pasta `.git` vazia ao lado faz o `can_update()` da v1 devolver falso ("cópia de
    desenvolvimento"), então essa v1 de reserva nunca se atualiza sozinha por cima da v2.
    """
    man = read_manifest()
    if man is None:
        raise MigrationError('não há backup da v1 para guardar')
    dest = os.path.join(P.v1_dir, 'my-gui')
    os.makedirs(dest, exist_ok=True)
    for name in V1_FILES[1:]:
        if name not in man['existed']:
            raise MigrationError(f'o backup da v1 não tem {name}')
        with open(os.path.join(P.backup, name), 'rb') as f:
            write_file(os.path.join(dest, name.split('/', 1)[1]), f.read(), 0o644)
    os.makedirs(os.path.join(P.v1_dir, '.git'), exist_ok=True)
    if 'bin/my' in man['existed']:
        with open(os.path.join(P.backup, 'bin/my'), 'rb') as f:
            write_file(os.path.join(P.v1_dir, 'my.v1'), f.read(), 0o755)


# ------------------------------------------------------------------ estado ---
def read_object(path):
    try:
        with open(path, encoding='utf-8') as f:
            doc = json.load(f)
    except (OSError, ValueError):
        return None
    return doc if isinstance(doc, dict) else None


def _text(v):
    return v if isinstance(v, str) else ''


def normalize_state(doc):
    """Deixa o documento no que a v2 lê, sem perder nada.

    O formato é o mesmo da v1: `ui` (alias, dbs, act, tabs) e `hist`. A v2 ignora o que não
    entende e preserva o resto, então aqui só se corrige o que a v2 descartaria: tipos errados.
    Chaves desconhecidas (como `sid` nas abas) ficam como estão, para a volta à v1.
    """
    out = dict(doc)
    ui = dict(doc['ui']) if isinstance(doc.get('ui'), dict) else {}
    tabs = []
    for t in ui.get('tabs') if isinstance(ui.get('tabs'), list) else []:
        if not isinstance(t, dict) or not isinstance(t.get('sql'), str):
            continue  # aba sem texto de SQL: nem a v1 nem a v2 sabem abrir
        t = dict(t)
        t['title'] = _text(t.get('title'))
        t['pinned'] = t.get('pinned') is True
        t['alias'] = _text(t.get('alias'))
        t['db'] = _text(t.get('db'))
        tabs.append(t)
    ui['tabs'] = tabs
    act = ui.get('act')
    act = act if isinstance(act, int) and not isinstance(act, bool) else 0
    ui['act'] = max(0, min(act, len(tabs) - 1)) if tabs else 0
    ui['alias'] = _text(ui.get('alias'))
    dbs = ui.get('dbs') if isinstance(ui.get('dbs'), dict) else {}
    ui['dbs'] = {k: v for k, v in dbs.items() if isinstance(v, str)}
    out['ui'] = ui
    if 'hist' in doc:
        hist = []
        for h in doc['hist'] if isinstance(doc['hist'], list) else []:
            if not isinstance(h, dict) or not isinstance(h.get('sql'), str):
                continue
            h = dict(h)
            h['alias'] = _text(h.get('alias'))
            h['db'] = _text(h.get('db'))
            t = h.get('t')
            h['t'] = int(t) if isinstance(t, (int, float)) and not isinstance(t, bool) and t >= 0 else 0
            hist.append(h)
        out['hist'] = hist[:MAX_HIST]
    return out


def save_state(doc):
    """Mesma gravação da v1: temporário 0600 + fsync + .bak da versão anterior + rename."""
    raw = json.dumps(doc, ensure_ascii=False).encode('utf-8')
    if len(raw) > MAX_STATE:
        raise MigrationError('o state.json ficaria grande demais')
    os.makedirs(P.conf, mode=0o700, exist_ok=True)
    tmp = P.state_json + '.tmp'
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, 'wb') as f:
        f.write(raw)
        f.flush()
        os.fsync(f.fileno())
    if read_object(P.state_json) is not None:
        os.replace(P.state_json, P.state_json + '.bak')
    os.replace(tmp, P.state_json)


def migrate_state():
    """Cópia de segurança da v1 + normalização. Devolve um resumo para o log."""
    src = P.state_json if read_object(P.state_json) is not None else P.state_json + '.bak'
    doc = read_object(src)
    if doc is None:
        return 'sem state.json da v1: a v2 começa com uma aba vazia'
    if not os.path.exists(P.state_v1):  # a cópia mais antiga é a da v1: nunca se sobrescreve
        with open(src, 'rb') as f:
            write_file(P.state_v1, f.read(), 0o600)
    new = normalize_state(doc)
    if new != doc or src != P.state_json:
        save_state(new)
    return f'state.json ok: {len(new["ui"]["tabs"])} aba(s), {len(new.get("hist", []))} item(ns) de histórico'


# ----------------------------------------------------------------- desktop ---
DESKTOP = """[Desktop Entry]
Type=Application
Name=my — MySQL
Comment=Cliente MySQL nativo (v2)
Exec={my} -g
TryExec={v2}
Icon={icon}
Terminal=false
Categories=Development;Database;
StartupWMClass=my-gui
"""


DESKTOP_SAVED_MARK = '.complete'


def switch_desktop():
    """Atalho da v2 (StartupWMClass `my-gui`); o do Chrome, que a v2 não usa, sai da frente.

    Os atalhos da v1 são copiados para `desktop_saved` e só então a marca `.complete` é
    gravada; sem ela, `restore_desktop()` não mexe em nada (o backup pode estar incompleto).
    """
    os.makedirs(P.desktop_saved, exist_ok=True)
    mark = os.path.join(P.desktop_saved, DESKTOP_SAVED_MARK)
    if os.path.exists(mark):
        os.remove(mark)
    for path in (P.desktop, P.chrome_desktop):
        saved = os.path.join(P.desktop_saved, os.path.basename(path))
        if os.path.isfile(path):
            shutil.copy2(path, saved)
        elif os.path.exists(saved):
            os.remove(saved)  # sobra de outra tentativa: a v1 de agora não tem esse atalho
    write_file(mark, b'', 0o644)
    icon = P.icon if os.path.isfile(P.icon) else os.path.join(P.share, 'my-gui.svg')
    write_file(P.desktop, DESKTOP.format(my=P.my, v2=P.v2_bin, icon=icon).encode('utf-8'), 0o644)
    if os.path.isfile(P.chrome_desktop):
        os.remove(P.chrome_desktop)
    if shutil.which('update-desktop-database'):
        subprocess.run(['update-desktop-database', P.apps], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       timeout=20, check=False)


def restore_desktop():
    """Volta os atalhos da v1, mas só se `switch_desktop()` chegou a guardar o backup completo."""
    if not os.path.isfile(os.path.join(P.desktop_saved, DESKTOP_SAVED_MARK)):
        return False
    for name in ('my-gui.desktop', 'chrome-127.0.0.1__-Default.desktop'):
        saved = os.path.join(P.desktop_saved, name)
        if os.path.isfile(saved):
            shutil.copy2(saved, os.path.join(P.apps, name))
    if not os.path.isfile(os.path.join(P.desktop_saved, 'my-gui.desktop')) and os.path.isfile(P.desktop):
        os.remove(P.desktop)  # a v1 não tinha esse atalho
    return True


# -------------------------------------------------------------- processos ---
_window_procs = []
_window_procs_lock = threading.Lock()


def _reap_window_procs():
    with _window_procs_lock:
        _window_procs[:] = [p for p in _window_procs if p.poll() is None]


def _group_alive(pgid):
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return False
    except OSError:
        return True  # EPERM: o grupo existe
    return True


def _wait_group(p, pgid, secs):
    """Espera o líder sair (e ser colhido) e, com `pgid`, o grupo inteiro esvaziar."""
    deadline = time.monotonic() + max(0.0, secs)
    while True:
        leader_gone = p.poll() is not None
        if leader_gone and (pgid is None or not _group_alive(pgid)):
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.05)


def _terminate_proc(p, wait_secs=2.0, kill_wait=1.0):
    """Encerra um subprocesso filho e o grupo dele (SIGTERM e, se insistir, SIGKILL) sem deixar órfão.

    Os filhos da ponte sobem com `start_new_session=True`, então `pid == pgid` e os netos
    (ex.: o `sleep` de um script, os helpers da v2) ficam no mesmo grupo: o sinal vai ao grupo.
    O grupo só é usado enquanto o líder não foi colhido (o PID dele não pode ter sido reciclado).
    """
    if p is None or p.poll() is not None:
        return
    pgid = None
    try:
        if os.getpgid(p.pid) == p.pid:
            pgid = p.pid
    except OSError:
        pass

    def _send(sig):
        try:
            if pgid is not None:
                os.killpg(pgid, sig)
            else:
                p.send_signal(sig)
        except OSError:
            pass

    _send(signal.SIGTERM)
    if _wait_group(p, pgid, wait_secs):
        return
    if pgid is not None and p.returncode is not None and not _group_alive(pgid):
        return
    _send(signal.SIGKILL)
    _wait_group(p, pgid, kill_wait)


def _proc_stat(pid, proc_root='/proc'):
    """Devolve `(state, ppid, starttime)` de `/proc/<pid>/stat`, ou None se já saiu."""
    try:
        with open(os.path.join(proc_root, str(pid), 'stat'), 'rb') as f:
            data = f.read()
        end = data.rfind(b')')
        if end == -1:
            return None
        rest = data[end + 2:].split()
        return rest[0].decode('ascii', 'replace'), int(rest[1]), rest[19].decode('ascii', 'replace')
    except (OSError, ValueError, IndexError):
        return None


def _norm_path_bytes(raw):
    if not raw:
        return b''
    try:
        return os.path.normpath(raw)
    except (ValueError, OSError):
        return b''


def _profile_variants(profile):
    if not profile:
        return set()
    raw = os.fsencode(profile)
    out = set()
    for p in (_norm_path_bytes(raw), _norm_path_bytes(os.path.realpath(raw))):
        if p and p != b'/':
            out.add(p)
    return out


def _cmdline_uses_profile(args, profiles):
    """Confere `--user-data-dir=<perfil>` ou `--user-data-dir <perfil>` (com normalização)."""
    if not profiles:
        return False
    prefix = b'--user-data-dir='

    def _matches(val):
        norm = _norm_path_bytes(val)
        if norm in profiles:
            return True
        if not norm:
            return False
        try:
            return _norm_path_bytes(os.path.realpath(norm)) in profiles
        except (OSError, ValueError):
            return False

    for i, arg in enumerate(args):
        if arg.startswith(prefix):
            if _matches(arg[len(prefix):]):
                return True
        elif arg == b'--user-data-dir' and i + 1 < len(args):
            if _matches(args[i + 1]):
                return True
    return False


def _ancestor_pids(pid, stats):
    out = {pid, 1}
    cur = pid
    while cur in stats:
        ppid = stats[cur][1]
        if ppid <= 0 or ppid in out:
            break
        out.add(ppid)
        cur = ppid
    return out


def _find_chrome_targets(proc_root='/proc'):
    """Mapeia `pid -> starttime` dos processos do Chrome do perfil dedicado e seus descendentes."""
    profiles = _profile_variants(P.chrome_profile)
    if not profiles:
        return {}
    # Chromium pode juntar todo o argv em /proc. Nesse caso, use também o PID
    # do SingletonLock do perfil para distinguir diretórios que contêm espaços.
    singleton_pid = None
    try:
        lock = os.readlink(os.path.join(P.chrome_profile, 'SingletonLock'))
        host, _, pid = lock.rpartition('-')
        if host == socket.gethostname() and pid.isascii() and pid.isdigit():
            singleton_pid = int(pid)
    except OSError:
        pass
    try:
        names = os.listdir(proc_root)
    except OSError:
        return {}
    my_uid = os.getuid()
    stats = {}
    for name in names:
        if not name.isdigit():
            continue
        pid = int(name)
        try:
            if os.stat(os.path.join(proc_root, name)).st_uid != my_uid:
                continue
        except OSError:
            continue
        st = _proc_stat(pid, proc_root)
        if st is None or st[0] == 'Z':
            continue
        stats[pid] = st
    protected = _ancestor_pids(os.getpid(), stats)
    matched = set()
    for pid in stats:
        if pid in protected:
            continue
        try:
            with open(os.path.join(proc_root, str(pid), 'cmdline'), 'rb') as f:
                raw = f.read()
            # só o NUL final é terminador; argumentos vazios no meio contam (`--user-data-dir ''`)
            args = raw[:-1].split(b'\0') if raw.endswith(b'\0') else (raw.split(b'\0') if raw else [])
        except OSError:
            continue
        if _cmdline_uses_profile(args, profiles):
            matched.add(pid)
        elif pid == singleton_pid and len(args) == 1:
            try:
                executable = os.path.basename(os.readlink(os.path.join(proc_root, str(pid), 'exe')))
            except OSError:
                continue
            if executable in ('chrome', 'chromium', 'chromium-browser', 'brave', 'msedge'):
                for profile in profiles:
                    marker = b' --user-data-dir=' + profile
                    if args[0].endswith(marker) or marker + b' ' in args[0]:
                        matched.add(pid)
                        break
    if not matched:
        return {}
    children = {}
    for pid, (_, ppid, _) in stats.items():
        children.setdefault(ppid, []).append(pid)
    all_pids = set(matched)
    stack = list(matched)
    while stack:
        cur = stack.pop()
        for child in children.get(cur, ()):
            if child not in all_pids and child not in protected:
                all_pids.add(child)
                stack.append(child)
    return {pid: stats[pid][2] for pid in all_pids}


def _alive_targets(targets, proc_root='/proc'):
    """Filtra só os `(pid, starttime)` ainda vivos (ignora zumbi e PID reciclado)."""
    _reap_window_procs()
    alive = {}
    for pid, start in targets.items():
        st = _proc_stat(pid, proc_root)
        if st is not None and st[0] != 'Z' and st[2] == start:
            alive[pid] = start
    return alive


def close_window(timeout=None, kill_wait=None, proc_root='/proc'):
    """Fecha o Chrome do perfil dedicado do my-gui e confirma o encerramento, sem órfãos."""
    timeout = CLOSE_WAIT_SECONDS if timeout is None else timeout
    kill_wait = CLOSE_KILL_WAIT if kill_wait is None else kill_wait
    targets = _find_chrome_targets(proc_root)
    if not targets:
        return dict(found=[], terminated=[], killed=[], remaining=[])

    def _signal_pids(pids, sig):
        sent = set()
        for pid in pids:
            try:
                os.kill(pid, sig)
                sent.add(pid)
            except (ProcessLookupError, PermissionError, OSError):
                pass
        return sent

    _signal_pids(sorted(targets), signal.SIGTERM)
    deadline = time.monotonic() + max(0.0, timeout)
    while True:
        for pid, start in _find_chrome_targets(proc_root).items():
            if targets.get(pid) != start:
                targets[pid] = start
                _signal_pids((pid,), signal.SIGTERM)
        still = _alive_targets(targets, proc_root)
        if not still or time.monotonic() >= deadline:
            break
        time.sleep(0.05)

    killed = set()
    if still:
        log(f'Chrome da v1 ainda ativo após SIGTERM ({sorted(still)}); forçando encerramento')
        killed |= _signal_pids(sorted(still), signal.SIGKILL)
        kill_deadline = time.monotonic() + max(0.0, kill_wait)
        while True:
            for pid, start in _find_chrome_targets(proc_root).items():
                if targets.get(pid) != start:
                    targets[pid] = start
                    killed |= _signal_pids((pid,), signal.SIGKILL)
            still = _alive_targets(targets, proc_root)
            if not still or time.monotonic() >= kill_deadline:
                break
            time.sleep(0.05)

    if still:
        log(f'aviso: processo(s) do Chrome da v1 ainda ativo(s): {sorted(still)}')
    terminated = sorted(p for p in targets if p not in still and p not in killed)
    killed_gone = sorted(p for p in killed if p not in still)
    return dict(found=sorted(targets), terminated=terminated, killed=killed_gone, remaining=sorted(still))


def launch_v2():
    """Abre a v2 e espera `PROBE_SECONDS`. Se ela cair nesse prazo, a migração falha."""
    os.makedirs(P.cache, exist_ok=True)
    out = open(os.path.join(P.cache, 'log'), 'ab')
    try:
        p = subprocess.Popen([P.v2_bin], stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True)
    except OSError as e:
        raise MigrationError(f'não consegui executar a v2: {e}')
    finally:
        out.close()
    deadline = time.monotonic() + PROBE_SECONDS
    while time.monotonic() < deadline:
        code = p.poll()
        if code is not None:
            # 0 = a v2 já estava aberta e repassou o pedido (instância única); o resto é queda
            if code == 0:
                return None
            raise MigrationError(f'a v2 fechou logo ao abrir (código {code}); veja ~/.cache/my-gui/log')
        time.sleep(0.1)
    return p


def spawn_v1_server():
    """Sobe o servidor da v1 restaurado, sem abrir janela. Devolve o instance.json dele."""
    os.makedirs(P.cache, exist_ok=True)
    out = open(os.path.join(P.cache, 'log'), 'ab')
    env = dict(os.environ, MY_GUI_NO_OPEN='1')
    try:
        p = subprocess.Popen([sys.executable, '-I', os.path.join(P.share, 'server.py')], env=env,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=out, start_new_session=True)
    finally:
        out.close()
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline and p.poll() is None:
        st = read_object(P.instance)
        if st and st.get('pid') == p.pid:
            try:
                req = urllib.request.Request(f"http://127.0.0.1:{st['port']}/api/ping",
                                             headers={'X-Token': st['token']})
                urllib.request.urlopen(req, timeout=1.5).read()
                return st
            except (OSError, ValueError, KeyError):
                pass
        time.sleep(0.25)
    _terminate_proc(p)
    return None


# --------------------------------------------------------------- migração ---
class Migration:
    """Uma migração: roda numa thread e expõe o andamento em `status()`."""

    def __init__(self):
        self.lock = threading.Lock()
        self.phase = 'starting'
        self.message = 'Preparando a migração…'
        self.error = None
        self.url = None
        self.finished_at = None
        self.installed_v2 = False
        self.touched = False  # já mexeu em algo que a volta precisa desfazer
        self.v2_proc = None

    def set(self, phase, message, **kw):
        with self.lock:
            self.phase, self.message = phase, message
            for k, v in kw.items():
                setattr(self, k, v)
        log(f'[{phase}] {message}')

    def status(self):
        with self.lock:
            return dict(phase=self.phase, message=self.message, error=self.error, url=self.url,
                        log=P.log, done=self.finished_at is not None)

    def finish(self, phase, message, **kw):
        self.set(phase, message, finished_at=time.monotonic(), **kw)

    def run(self):
        try:
            self.migrate()
        except Exception as e:  # noqa: qualquer falha volta para a v1
            reason = str(e) if isinstance(e, MigrationError) else f'{type(e).__name__}: {e}'
            log(f'falhou: {reason}')
            self.rollback(reason)

    def migrate(self):
        ver = version()
        if not native_supported():
            raise MigrationError('a v2 nativa só existe para Linux x86_64')
        if read_manifest() is None:
            raise MigrationError('não encontrei o backup da v1 (a migração só roda pelo botão Atualizar da v1)')
        self.set('downloading', f'Baixando a v2 ({ver})…')
        binary = download_binary(ver)
        self.set('installing', 'Guardando a v1 e instalando a v2…')
        self.touched = True
        keep_v1()
        write_file(P.v2_bin, binary, 0o755)
        self.installed_v2 = True
        self.set('state', 'Conferindo abas, SQL e histórico…')
        log(migrate_state())
        write_file(P.v2_flag, f'{ver}\n'.encode(), 0o644)
        self.set('desktop', 'Trocando o atalho e o ícone…')
        switch_desktop()
        marker = json.dumps(dict(version=ver, at=int(time.time()), v1=P.v1_dir, backup=P.backup,
                                 chrome_profile=P.chrome_profile)).encode('utf-8')
        write_file(P.migrated, marker, 0o644)  # a v2 apaga o backup da v1 depois de 7 dias
        self.set('launching', 'Abrindo a v2…')
        self.v2_proc = launch_v2()
        # `closing` não é fase final: a janela continua consultando o status, então se
        # `close_window()` falhar e o rollback rodar ela mostra a volta para a v1 (e não um
        # "Pronto!" preso). `done` só sai depois que o fechamento deu certo.
        self.set('closing', 'A v2 está aberta; fechando esta janela…')
        drop_instance()
        if close_window()['remaining']:
            raise MigrationError('não foi possível encerrar o navegador da v1')
        self.finish('done', 'Pronto! A v2 está aberta.')

    def rollback(self, reason):
        self.set('rollingback', 'A migração falhou; voltando para a v1…', error=reason)
        try:
            _terminate_proc(self.v2_proc)
            self.v2_proc = None
            if self.touched:
                restore_desktop()
                for path in (P.v2_flag, P.migrated):
                    if os.path.exists(path):
                        os.remove(path)
                if self.installed_v2 and os.path.exists(P.v2_bin):
                    os.remove(P.v2_bin)
                if read_object(P.state_json) is None and read_object(P.state_v1) is not None:
                    with open(P.state_v1, 'rb') as f:
                        write_file(P.state_json, f.read(), 0o600)
                shutil.rmtree(P.v1_dir, ignore_errors=True)
            restored = restore_v1_files()
        except Exception as e:  # noqa
            self.finish('failed', f'A volta para a v1 falhou ({e}). Rode: python3 -I {os.path.join(P.share, "server.py")} --rollback',
                        error=reason)
            return
        drop_instance()  # senão o servidor da v1 tomaria este por uma "instância antiga" e o encerraria
        st = spawn_v1_server()
        if not st:
            self.finish('failed', f'Voltei os arquivos da v1 (v{restored}), mas ela não iniciou. Abra com: my --v1', error=reason)
            return
        url = f"http://127.0.0.1:{st['port']}/?t={st['token']}"
        self.finish('rolledback', f'Voltei para a v1 (v{restored}). Motivo: {reason}', error=reason, url=url)


MIG = Migration()
TOKEN = secrets.token_urlsafe(24)
_codes, _codes_lock = {}, threading.Lock()
_HANDOFF_ACK = threading.Event()
CODE_TTL = 120
PORT = 0
last_ping = time.monotonic()
started = time.monotonic()


def new_code():
    code = secrets.token_urlsafe(24)
    now = time.monotonic()
    with _codes_lock:
        for c, exp in list(_codes.items()):
            if exp < now:
                del _codes[c]
        _codes[code] = now + CODE_TTL
    return code


def take_code(code):
    if not code:
        return False
    with _codes_lock:
        exp = _codes.pop(code, None)
    return exp is not None and exp >= time.monotonic()


def write_instance():
    os.makedirs(P.cache, exist_ok=True)
    fd = os.open(P.instance, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, 'w') as f:
        json.dump(dict(port=PORT, token=TOKEN, pid=os.getpid(), ver=code_version()), f)


def drop_instance():
    """Remove o instance.json só se ele ainda for deste processo."""
    st = read_object(P.instance)
    if st and st.get('pid') == os.getpid():
        try:
            os.remove(P.instance)
        except OSError:
            pass


def code_version():
    h = hashlib.sha1()
    for n in ('server.py', 'index.html', 'my-gui.svg', 'VERSION'):
        try:
            with open(os.path.join(P.share, n), 'rb') as f:
                h.update(f.read())
        except OSError:
            pass
    return h.hexdigest()[:12]


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *a):
        pass

    def _send(self, code, body, ctype='application/json'):
        if isinstance(body, (dict, list)):
            body = json.dumps(body, ensure_ascii=False).encode()
        elif isinstance(body, str):
            body = body.encode()
        self.send_response(code)
        self.send_header('Content-Type', ctype)
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Cache-Control', 'no-store')
        self.send_header('X-Content-Type-Options', 'nosniff')
        self.end_headers()
        self.wfile.write(body)

    def _guard(self):
        return self.headers.get('Host', '').rsplit(':', 1)[0] in ('127.0.0.1', 'localhost')

    def _tok_ok(self):
        return hmac.compare_digest(self.headers.get('X-Token', ''), TOKEN)

    def do_GET(self):
        global last_ping
        if not self._guard():
            return self._send(403, 'forbidden', 'text/plain')
        u = urllib.parse.urlparse(self.path)
        qs = urllib.parse.parse_qs(u.query)
        if u.path == '/' and (hmac.compare_digest(qs.get('t', [''])[0], TOKEN) or take_code(qs.get('c', [''])[0])):
            _HANDOFF_ACK.set()
            if _HTML_CACHE is not None:
                tpl = _HTML_CACHE
            else:
                with open(HTML_PATH, encoding='utf-8') as f:
                    tpl = f.read()
            html = tpl.replace('__TOKEN__', TOKEN)
            return self._send(200, html, 'text/html; charset=utf-8')
        if u.path == '/icon.svg':
            if _ICON_CACHE is not None:
                return self._send(200, _ICON_CACHE, 'image/svg+xml')
            try:
                with open(os.path.join(P.share, 'my-gui.svg'), 'rb') as f:
                    return self._send(200, f.read(), 'image/svg+xml')
            except OSError:
                return self._send(404, 'not found', 'text/plain')
        if u.path in ('/api/ping', '/api/status') and self._tok_ok():
            _HANDOFF_ACK.set()
            last_ping = time.monotonic()
            return self._send(200, MIG.status() if u.path == '/api/status' else {})
        self._send(404, 'not found', 'text/plain')

    def do_POST(self):
        # a v1 faz POST em /api/ping; responder igual deixa o servidor de transição transparente
        if not self._guard():
            return self._send(403, 'forbidden', 'text/plain')
        n = int(self.headers.get('Content-Length') or 0)
        if n:
            self.rfile.read(min(n, 1_000_000))
        if self.path.startswith('/api/ping') and self._tok_ok():
            return self._send(200, {})
        self._send(404, 'not found', 'text/plain')


def watchdog():
    """Sai quando a migração terminou e a janela já leu o resultado (ou passou o prazo)."""
    while True:
        time.sleep(min(1.0, max(0.05, LINGER_SECONDS / 2)))
        now = time.monotonic()
        done = MIG.finished_at
        if (done and now - done > LINGER_SECONDS) or now - started > MAX_LIFETIME:
            drop_instance()
            os._exit(0)


def open_window(url):
    if os.environ.get('MY_GUI_NO_OPEN'):
        print(url, flush=True)
        return
    for b in ('google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser', 'brave-browser', 'microsoft-edge'):
        exe = shutil.which(b)
        if exe:
            args = [exe, f'--user-data-dir={P.chrome_profile}', f'--app={url}', '--no-first-run',
                    '--no-default-browser-check', '--password-store=basic']
            proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
            with _window_procs_lock:
                _window_procs.append(proc)
            return
    webbrowser.open(url)


def main():
    global PORT
    if len(sys.argv) > 1 and sys.argv[1] == '--rollback':
        try:
            print('Restaurado para a v' + restore_v1_files())
        except (OSError, MigrationError) as e:
            sys.exit(f'Não há como restaurar: {e}')
        return
    os.makedirs(P.cache, exist_ok=True)
    lock = open(P.lock, 'w')
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        return  # já há uma migração em andamento: nunca duas ao mesmo tempo
    _load_assets()
    # `v1 update_apply` espera o instance.json deste processo, então a janela e a migração só
    # começam depois que o servidor responde
    srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    srv.daemon_threads = True
    PORT = srv.server_address[1]
    write_instance()

    def _bye(*_):
        drop_instance()
        os._exit(1)
    for sg in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sg, _bye)
    def _run_migration():
        # espera o ping inicial do _spawn_server da v1 (ou a abertura da página) para que um
        # rollback imediato não apague instance.json antes da v1 confirmar que a ponte subiu
        _HANDOFF_ACK.wait(timeout=HANDOFF_WAIT_SECONDS)
        MIG.run()

    threading.Thread(target=watchdog, daemon=True).start()
    threading.Thread(target=_run_migration, daemon=True).start()
    open_window(f'http://127.0.0.1:{PORT}/?c={new_code()}')
    srv.serve_forever()


if __name__ == '__main__':
    main()
