// Roda a v1 (my-gui/server.py) num HOME isolado e o Chrome headless pelo protocolo DevTools,
// executa as mesmas cenas de scenes.json e salva um PNG por cena, no mesmo tamanho da janela
// nativa (1280×800). Sem dependências: Node 22+ (WebSocket nativo).
//
//   node v1.mjs SAÍDA [light|dark]     (MYGUI_DSN vem do ambiente)
import {spawn} from 'node:child_process';
import {mkdtempSync, mkdirSync, readFileSync, writeFileSync, existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {setTimeout as sleep} from 'node:timers/promises';

const here = dirname(fileURLToPath(import.meta.url));
// MYGUI_V1_DIR aponta outra cópia da v1 (por exemplo, um worktree com uma correção).
const v1dir = process.env.MYGUI_V1_DIR || join(here, '../../../../my-gui');
const [out, theme = 'light'] = process.argv.slice(2);
const dsn = process.env.MYGUI_DSN;
if (!out || !dsn) throw new Error('uso: MYGUI_DSN=… node v1.mjs SAÍDA [light|dark]');
mkdirSync(out, {recursive: true});
const scenes = JSON.parse(readFileSync(join(here, 'scenes.json'), 'utf8'));

// Um HOME novo por cena, só com a conexão da cena: não lê nem mexe no ~/.myclirc de quem roda,
// e a cena não herda as abas salvas da anterior.
function freshHome() {
  const home = mkdtempSync(join(tmpdir(), 'mygui-v1-'));
  writeFileSync(join(home, '.myclirc'), `[alias_dsn]\ncena = ${dsn}${dsn.includes('?') ? '' : '?ssl=false'}\n`, {mode: 0o600});
  return home;
}

async function startServer() {
  const home = freshHome();
  const srv = spawn('python3', [join(v1dir, 'server.py'), 'cena'],
    {env: {...process.env, HOME: home, MY_GUI_NO_OPEN: '1'}, stdio: ['ignore', 'pipe', 'inherit']});
  const url = await new Promise((ok, fail) => {
    srv.stdout.on('data', d => { const m = String(d).match(/http:\/\/\S+/); if (m) ok(m[0]); });
    srv.on('exit', c => fail(new Error('server.py saiu: ' + c)));
  });
  return {srv, url};
}

const profile = mkdtempSync(join(tmpdir(), 'mygui-chrome-'));
const chrome = spawn('google-chrome', ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`,
  '--window-size=1280,800', '--hide-scrollbars', '--no-first-run', 'about:blank'], {stdio: 'ignore'});
let port;
for (let i = 0; i < 100 && !port; i++) {
  await sleep(100);
  const f = join(profile, 'DevToolsActivePort');
  if (existsSync(f)) port = readFileSync(f, 'utf8').split('\n')[0];
}
const page = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find(t => t.type === 'page');
const ws = new WebSocket(page.webSocketDebuggerUrl);
await new Promise(ok => ws.addEventListener('open', ok));
let seq = 0;
const waiting = new Map();
ws.addEventListener('message', e => {
  const m = JSON.parse(e.data);
  if (m.id && waiting.has(m.id)) { waiting.get(m.id)(m); waiting.delete(m.id); }
  if (m.method === 'Runtime.exceptionThrown') console.error('v1 exceção:', m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text);
  if (m.method === 'Runtime.consoleAPICalled' && m.params.type === 'error') console.error('v1 console:', m.params.args.map(a => a.value ?? a.description).join(' '));
  if (m.method === 'Network.responseReceived' && m.params.response.status >= 400) console.error('v1 HTTP', m.params.response.status, m.params.response.url);
});
const cdp = (method, params = {}) => new Promise(ok => { const id = ++seq; waiting.set(id, ok); ws.send(JSON.stringify({id, method, params})); });

await cdp('Runtime.enable');
await cdp('Network.enable');
await cdp('Emulation.setDeviceMetricsOverride', {width: 1280, height: 800, deviceScaleFactor: 1, mobile: false});
await cdp('Emulation.setEmulatedMedia', {features: [{name: 'prefers-color-scheme', value: theme}]});

// Teclas na sintaxe do GPUI ("ctrl-enter") → eventos do Chrome.
const KEYS = {enter: ['Enter', 'Enter', 13], escape: ['Escape', 'Escape', 27], tab: ['Tab', 'Tab', 9], f5: ['F5', 'F5', 116]};
async function key(spec) {
  const parts = spec.split('-'), name = parts.pop();
  const mods = parts.reduce((m, p) => m | ({alt: 1, ctrl: 2, cmd: 4, shift: 8}[p] || 0), 0);
  const [k, code, vk] = KEYS[name] || [name, 'Key' + name.toUpperCase(), name.toUpperCase().charCodeAt(0)];
  for (const type of ['rawKeyDown', 'keyUp'])
    await cdp('Input.dispatchKeyEvent', {type, modifiers: mods, key: k, code, windowsVirtualKeyCode: vk});
}

for (const scene of scenes) {
  const {srv, url} = await startServer();
  await cdp('Page.navigate', {url});
  await sleep(2500);
  for (const step of scene.steps) {
    if (step.wait) await sleep(step.wait);
    else if (step.focus) await cdp('Runtime.evaluate', {expression: "document.querySelector('#ed .cm-content').focus()"});
    else if (step.text) await cdp('Input.insertText', {text: step.text});
    else if (step.key) await key(step.key);
    else if (step.click) for (const type of ['mousePressed', 'mouseReleased'])
      await cdp('Input.dispatchMouseEvent', {type, x: step.click[0], y: step.click[1], button: 'left', clickCount: 1});
    await sleep(50);
  }
  await sleep(300);
  const {result} = await cdp('Page.captureScreenshot', {format: 'png'});
  const path = join(out, `${scene.name}-${theme}.png`);
  writeFileSync(path, Buffer.from(result.data, 'base64'));
  console.log(path);
  srv.kill('SIGTERM');
}
ws.close();
chrome.kill();
