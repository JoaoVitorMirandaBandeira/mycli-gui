// Um `const`/`let`/`class` no topo de um <script> esconde a global do navegador com o mesmo nome
// no script inteiro. Usar o nome antes da declaração dá ReferenceError (zona morta temporal) e a
// página para de carregar, como aconteceu com `history` (do CodeMirror) × `history.replaceState`.
const assert = require('node:assert/strict');
const {test} = require('node:test');
const {html} = require('./v1.cjs');

// Globais do navegador que um nome de módulo pode esconder sem ninguém notar.
const BROWSER = new Set(['history', 'location', 'navigator', 'document', 'screen', 'name', 'status', 'open', 'close',
  'print', 'focus', 'blur', 'scroll', 'find', 'event', 'top', 'parent', 'length', 'origin', 'performance', 'crypto',
  'fetch', 'alert', 'confirm', 'prompt', 'localStorage', 'sessionStorage', 'getSelection', 'self', 'frames']);

function* inlineScripts() {
  for (const m of html.matchAll(/<script>([\s\S]*?)<\/script>/g)) yield m[1];
}

function topLevelNames(script) {
  const out = [];
  for (const m of script.matchAll(/^(?:const|let|class)\s+(\{[^}]*\}|[\w$]+)/gm)) {
    const names = m[1].startsWith('{') ? m[1].slice(1, -1).split(',').map(s => s.split(':').pop().trim()) : [m[1]];
    for (const n of names) if (n) out.push({name: n, at: m.index});
  }
  return out;
}

test('nenhuma global do navegador é usada antes de ser escondida por uma declaração do script', () => {
  const problems = [];
  for (const script of inlineScripts()) {
    for (const {name, at} of topLevelNames(script)) {
      if (!BROWSER.has(name)) continue;
      const before = script.slice(0, at);
      const use = new RegExp(`(?<![.\\w$])${name}\\s*[.(\\[]`).exec(before);
      if (use) problems.push(`${name}: usado antes da declaração (…${before.slice(Math.max(0, use.index - 40), use.index + 40)}…)`);
    }
  }
  assert.deepEqual(problems, []);
});
