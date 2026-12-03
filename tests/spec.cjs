// Leitura das fixtures de tests/spec/ e normalização dos resultados da v1 no formato delas.
// O formato está descrito em tests/spec/README.md; a v2 implementa a mesma normalização.
const {readFileSync} = require('node:fs');
const {join} = require('node:path');
const v = require('./v1.cjs');

const DIR = join(__dirname, 'spec');
const CURSOR = '‸';
const load = name => JSON.parse(readFileSync(join(DIR, name), 'utf8'));

// "doc" é um texto ou uma lista de [trecho, repetições] (para documentos grandes).
const buildDoc = doc => typeof doc === 'string' ? doc : doc.map(([text, n]) => text.repeat(n)).join('');
function cursorDoc(doc) {
  const raw = buildDoc(doc), pos = raw.indexOf(CURSOR);
  if (pos < 0 || raw.indexOf(CURSOR, pos + 1) >= 0) throw new Error('a fixture precisa de exatamente um cursor ' + CURSOR);
  return {text: raw.slice(0, pos) + raw.slice(pos + 1), pos};
}

// Números com 6 algarismos significativos: a comparação não depende de arredondamento de float.
const round = x => typeof x === 'number' && isFinite(x) && !Number.isInteger(x) ? Number(x.toPrecision(6)) : x;
const cssColor = s => /--a-(\w+)/.exec(s)?.[1] ?? s;

function planInput(c) {
  const plan = typeof c.plan === 'string' ? load(join('plans', c.plan + '.json')).plan : c.plan;
  const P = {root: v.PlanCore.parse(plan), alias: c.alias || {}};
  return v.PlanCore.analyze(P);
}
function nodeIndex(P) {
  const ids = new Map();
  v.PlanCore.walk(P.root, n => ids.set(n, ids.size));
  return ids;
}
function insight(ids, x) {
  const r = {sev: x.sev, node: ids.get(x.n), t: x.t, p: x.p};
  if (x.fix) r.fix = {sql: x.fix.sql, why: x.fix.why};
  return r;
}
function planModel(c) {
  const P = planInput(c), ids = nodeIndex(P), nodes = [];
  v.PlanCore.walk(P.root, (n, _p, depth) => {
    const est = {};
    for (const k of ['rows', 'scan', 'filtered', 'cost', 'read', 'eval', 'prefix', 'data'])
      if (n.est[k] != null) est[k] = round(n.est[k]);
    const o = {depth, kind: n.kind, title: n.kind === 'nl' ? null : String(n.title)};
    if (n.kind === 'table') Object.assign(o, {access: n.access ?? null, key: n.key ?? null,
      color: v.PlanCore.ACC[n.access]?.c || 'gray'});
    o.flags = n.flags;
    o.est = est;
    o.pct = round(n.pct);
    o.mult = round(n.mult);
    if (n.kind === 'nl') o.joins = n.joins;
    if (n.cond) o.cond = n.cond;
    if (n.detail) o.detail = n.detail;
    if (n.frame) o.frame = n.frame;
    for (const k of ['sub', 'dependent', 'derived']) if (n[k]) o[k] = true;
    nodes.push(o);
  });
  return {total: round(P.total), nodes, insights: P.ins.map(x => insight(ids, x))};
}
function rewriteResult(c) {
  const P = planInput(c);
  return JSON.parse(JSON.stringify(v.PlanRewrite.rewrites(c.sql, P, c.notes || [], c.server)));
}
function adviceResult(c) {
  const P = planInput(c), ids = nodeIndex(P);
  return v.PlanRewrite.advice(c.sql, P).map(x => insight(ids, x));
}

const acCache = new WeakMap();
function acResult(schema, doc, force) {
  let ac = acCache.get(schema);
  if (!ac) acCache.set(schema, ac = v.autocompleteWith(schema));
  const {text, pos} = cursorDoc(doc);
  const r = ac(v.EditorState.create({doc: text}), pos, force);
  return r ? {prefix: r.prefix, items: r.items.map(i => [i.t, i.label, i.detail || ''])} : null;
}

module.exports = {CURSOR, load, buildDoc, cursorDoc, round, cssColor, planModel, rewriteResult, adviceResult, acResult};
