"""Testes do empacotamento .deb da v2 para Linux (tools/make-linux-deb.sh, #28)."""
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / 'tools' / 'make-linux-deb.sh'


def make_elf(path: Path, machine: int) -> Path:
    """Grava um cabeçalho ELF64 little-endian mínimo com o e_machine dado (0x3e = x86-64)."""
    hdr = bytearray(64)
    hdr[0:4] = b'\x7fELF'
    hdr[4] = 2  # ELFCLASS64
    hdr[5] = 1  # ELFDATA2LSB
    hdr[6] = 1  # EV_CURRENT
    hdr[16:18] = (3).to_bytes(2, 'little')  # ET_DYN (PIE)
    hdr[18:20] = machine.to_bytes(2, 'little')
    path.write_bytes(bytes(hdr))
    path.chmod(0o755)
    return path


def run_deb(out_dir: Path, bin_path: Path, version: str):
    env = os.environ.copy()
    env['MYGUI_BIN'] = str(bin_path)
    env['MYGUI_VERSION'] = version
    return subprocess.run(
        [str(SCRIPT), str(out_dir)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
    )


@unittest.skipUnless(shutil.which('dpkg-deb'), 'dpkg-deb indisponível neste sistema')
class LinuxDebPackageTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.out = self.base / 'dist'
        self.bin = make_elf(self.base / 'my-gui', 0x3E)

    def tearDown(self):
        self.tmp.cleanup()

    def test_prerelease_deb_metadata_contents_and_checksum(self):
        res = run_deb(self.out, self.bin, '2.0.0-alpha.36')
        self.assertEqual(res.returncode, 0, res.stderr)

        deb = self.out / 'my-gui-v2.0.0-alpha.36-linux-amd64.deb'
        sha = self.out / 'my-gui-v2.0.0-alpha.36-linux-amd64.deb.sha256'
        self.assertTrue(deb.is_file(), 'arquivo .deb não foi gerado')
        self.assertTrue(sha.is_file(), 'arquivo .sha256 não foi gerado')

        chk = subprocess.run(['sha256sum', '-c', sha.name], cwd=self.out, capture_output=True, text=True)
        self.assertEqual(chk.returncode, 0, chk.stderr)

        def field(name: str) -> str:
            r = subprocess.run(['dpkg-deb', '--field', str(deb), name], capture_output=True, text=True, check=True)
            return r.stdout.strip()

        self.assertEqual(field('Package'), 'my-gui')
        self.assertEqual(field('Version'), '2.0.0~alpha.36')
        self.assertEqual(field('Architecture'), 'amd64')
        self.assertGreater(int(field('Installed-Size')), 0)
        self.assertTrue(field('Maintainer'))
        self.assertTrue(field('Homepage'))
        self.assertTrue(field('Description'))

        depends = field('Depends')
        for dep in ('libc6 (>= 2.35)', 'libgcc-s1', 'libxcb1', 'libxkbcommon0', 'libxkbcommon-x11-0'):
            self.assertIn(dep, depends)

        if shutil.which('dpkg'):
            cmp_res = subprocess.run(['dpkg', '--compare-versions', '2.0.0~alpha.36', 'lt', '2.0.0'])
            self.assertEqual(cmp_res.returncode, 0, 'prévia Debian (~) deve ordenar antes da versão final')

        listing = subprocess.run(['dpkg-deb', '--contents', str(deb)], capture_output=True, text=True, check=True).stdout
        entries = {}
        for line in listing.splitlines():
            parts = line.split()
            if len(parts) >= 6:
                entries[parts[5]] = (parts[0], parts[1])

        expected_modes = {
            './usr/bin/my-gui': '-rwxr-xr-x',
            './usr/share/applications/my-gui.desktop': '-rw-r--r--',
            './usr/share/icons/hicolor/scalable/apps/my-gui.svg': '-rw-r--r--',
            './usr/share/doc/my-gui/copyright': '-rw-r--r--',
            './usr/share/doc/my-gui/LICENSE': '-rw-r--r--',
            './usr/share/doc/my-gui/THIRD-PARTY-NOTICES.md': '-rw-r--r--',
        }
        for path, mode in expected_modes.items():
            self.assertIn(path, entries, f'faltando {path} no .deb')
            self.assertEqual(entries[path], (mode, 'root/root'), f'permissão/dono errado em {path}')
        self.assertNotIn('./usr/bin/my', entries, 'o .deb da v2 não deve sobrescrever o binário my da v1')

        extracted = self.base / 'extracted'
        subprocess.run(['dpkg-deb', '-x', str(deb), str(extracted)], check=True)
        self.assertEqual((extracted / 'usr/bin/my-gui').read_bytes(), self.bin.read_bytes())
        self.assertEqual(
            (extracted / 'usr/share/icons/hicolor/scalable/apps/my-gui.svg').read_bytes(),
            (ROOT / 'my-gui/my-gui.svg').read_bytes(),
        )

        desktop_path = extracted / 'usr/share/applications/my-gui.desktop'
        desktop_text = desktop_path.read_text(encoding='utf-8')
        desktop = dict(line.split('=', 1) for line in desktop_text.splitlines() if '=' in line)
        main_rs = (ROOT / 'poc/gpui/crates/mygui/src/main.rs').read_text(encoding='utf-8')
        app_id = re.search(r'app_id:\s*Some\("([^"]+)"', main_rs).group(1)

        self.assertEqual(desktop['Type'], 'Application')
        self.assertEqual(desktop['Exec'], '/usr/bin/my-gui')
        self.assertEqual(desktop['Icon'], 'my-gui')
        self.assertEqual(desktop['Terminal'], 'false')
        self.assertEqual(desktop['StartupWMClass'], app_id)

        if shutil.which('desktop-file-validate'):
            val = subprocess.run(['desktop-file-validate', str(desktop_path)], capture_output=True, text=True)
            self.assertEqual(val.returncode, 0, val.stdout + val.stderr)

    def test_final_version_keeps_plain_semver(self):
        res = run_deb(self.out, self.bin, '2.0.0')
        self.assertEqual(res.returncode, 0, res.stderr)
        deb = self.out / 'my-gui-v2.0.0-linux-amd64.deb'
        self.assertTrue(deb.is_file())
        ver = subprocess.run(['dpkg-deb', '--field', str(deb), 'Version'], capture_output=True, text=True, check=True)
        self.assertEqual(ver.stdout.strip(), '2.0.0')

    def test_rejects_invalid_version_and_wrong_arch(self):
        bad_ver = run_deb(self.out, self.bin, '2.0')
        self.assertNotEqual(bad_ver.returncode, 0)

        arm_bin = make_elf(self.base / 'my-gui-arm64', 0xB7)  # EM_AARCH64
        bad_arch = run_deb(self.out, arm_bin, '2.0.0-alpha.36')
        self.assertNotEqual(bad_arch.returncode, 0)
        self.assertFalse(any(self.out.glob('*.deb')) if self.out.exists() else False)

        script_bin = self.base / 'not-elf'
        script_bin.write_text('#!/bin/sh\necho oi\n', encoding='utf-8')
        script_bin.chmod(0o755)
        bad_script = run_deb(self.out, script_bin, '2.0.0-alpha.36')
        self.assertNotEqual(bad_script.returncode, 0)


class PrereleaseWorkflowDebTest(unittest.TestCase):
    def test_prerelease_workflow_builds_and_publishes_deb(self):
        wf = (ROOT / '.github/workflows/prerelease-v2.yml').read_text(encoding='utf-8')
        self.assertIn('tools/make-linux-deb.sh dist', wf)
        self.assertIn('my-gui-${TAG}-linux-amd64.deb', wf)
        self.assertIn('"dist/$deb"', wf)
        self.assertIn('"dist/$deb.sha256"', wf)


if __name__ == '__main__':
    unittest.main()
