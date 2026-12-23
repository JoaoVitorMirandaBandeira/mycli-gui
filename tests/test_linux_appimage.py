"""Testes do empacotamento AppImage da v2 para Linux (tools/make-linux-appimage.sh, #28)."""
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / 'tools' / 'make-linux-appimage.sh'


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


def run_script(out_dir: Path, bin_path: Path, version: str, extra_env=None):
    env = os.environ.copy()
    env['MYGUI_BIN'] = str(bin_path)
    env['MYGUI_VERSION'] = version
    if extra_env:
        env.update(extra_env)
    return subprocess.run(
        [str(SCRIPT), str(out_dir)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
    )


class LinuxAppImageScriptTest(unittest.TestCase):
    def test_rejeita_versao_invalida_e_elf_errado_sem_baixar(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            out = base / 'dist'
            x86 = make_elf(base / 'my-gui', 0x3E)
            bad_ver = run_script(out, x86, '2.0')
            self.assertNotEqual(bad_ver.returncode, 0)
            self.assertIn('versão', bad_ver.stderr.lower())

            arm = make_elf(base / 'my-gui-arm64', 0xB7)
            bad_arch = run_script(out, arm, '2.0.0-alpha.36')
            self.assertNotEqual(bad_arch.returncode, 0)
            self.assertIn('ELF', bad_arch.stderr)
            self.assertFalse(any(out.glob('*.AppImage')) if out.exists() else False)

    def test_recusa_arquivo_baixado_com_lixo_sem_gerar_pacote(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            fakebin = base / 'bin'
            fakebin.mkdir()
            curl = fakebin / 'curl'
            curl.write_text(
                '#!/bin/sh\n'
                'while [ "$#" -gt 0 ]; do\n'
                '  if [ "$1" = "-o" ]; then printf "nao e o arquivo esperado" > "$2"; exit 0; fi\n'
                '  shift\n'
                'done\n'
                'exit 1\n',
                encoding='utf-8',
            )
            curl.chmod(0o755)
            out = base / 'dist'
            x86 = make_elf(base / 'my-gui', 0x3E)
            path = f'{fakebin}{os.pathsep}{os.environ.get("PATH", "")}'
            result = run_script(out, x86, '2.0.0-alpha.36', {'PATH': path})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('SHA-256', result.stderr)
            self.assertFalse(any(out.glob('*.AppImage')) if out.exists() else False)

    def test_ferramentas_fixas_conferidas_por_sha256_e_sem_continuous(self):
        text = SCRIPT.read_text(encoding='utf-8')
        self.assertNotIn('/continuous/', text)
        for name, version in [('appimagetool', '1.9.1'), ('runtime', '20251108')]:
            url = re.search(rf'^{name}_url="([^"]+)"', text, re.M)
            sha = re.search(rf'^{name}_sha256="([0-9a-f]{{64}})"', text, re.M)
            self.assertIsNotNone(url, f'{name}_url ausente')
            self.assertIsNotNone(sha, f'{name}_sha256 deve ter 64 hex')
            self.assertTrue(url.group(1).startswith('https://github.com/AppImage/'))
            self.assertIn(f'/releases/download/{version}/', url.group(1))
        self.assertLess(text.index('verify_sha256 "$stage/appimagetool"'), text.index('chmod 755 "$stage/appimagetool"'))
        self.assertIn('ln -s usr/bin/my-gui "$appdir/AppRun"', text)

    def test_reaproveita_desktop_e_workflow_publica_appimage(self):
        self.assertIn('my-gui/my-gui.desktop.in', SCRIPT.read_text(encoding='utf-8'))
        deb = (ROOT / 'tools/make-linux-deb.sh').read_text(encoding='utf-8')
        self.assertIn('my-gui/my-gui.desktop.in', deb)
        self.assertNotIn('[Desktop Entry]', deb)

        wf = (ROOT / '.github/workflows/release-v2.yml').read_text(encoding='utf-8')
        self.assertIn('tools/make-linux-appimage.sh dist', wf)
        self.assertIn('--appimage-extract-and-run --version', wf)
        self.assertIn('appimage="my-gui-${TAG}-linux-x86_64.AppImage"', wf)
        self.assertIn('"dist/$appimage.sha256"', wf)
        self.assertIn('bash tools/sign-release.sh "${checksums[@]}"', wf)
        self.assertIn('AppImage', wf)

    def test_notas_da_release_definem_appimage_no_proprio_passo(self):
        wf = (ROOT / '.github/workflows/release-v2.yml').read_text(encoding='utf-8')
        match = re.search(
            r'^      - name: Criar rascunho e enviar arquivos\n(.*?)(?=^      - |\Z)',
            wf,
            re.S | re.M,
        )
        self.assertIsNotNone(match, 'passo "Criar rascunho e enviar arquivos" ausente')
        step = match.group(1)
        self.assertIn('${appimage}', step)
        self.assertIn('appimage="my-gui-${TAG}-linux-x86_64.AppImage"', step)
        self.assertLess(
            step.index('appimage="my-gui-${TAG}-linux-x86_64.AppImage"'),
            step.index('${appimage}'),
            'appimage precisa ser definido antes de ser usado nas notas',
        )


if __name__ == '__main__':
    unittest.main()
