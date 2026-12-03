// Roda as fixtures de tests/spec/ contra as regras do front da v1 (my-gui/index.html).
// A v2 roda as mesmas fixtures: se as duas passam, as duas se comportam igual. Formato: tests/spec/README.md.
const assert = require('node:assert/strict');
const {describe, test} = require('node:test');
const v = require('./v1.cjs');
const S = require('./spec.cjs');

const outcome = fn => { try { return {value: fn()}; } catch (e) { return {error: e.message}; } };

describe('sql-statements.json: delimitação das instruções', () => {
  for (const {name, sql, statements, error} of S.load('sql-statements.json')) {
    test(name, () => {
      if (error) return assert.throws(() => v.sqlStatements(sql), {message: new RegExp(error)});
      const parsed = v.sqlStatements(sql).map(({from, to, bodyEnd, delimiter}) =>
        sql.slice(from, to > bodyEnd ? to - delimiter.length : to).trimEnd());
      assert.deepEqual(parsed, statements);
    });
  }
});

describe('sql-command.json: comando sem comentários nem textos', () => {
  for (const c of S.load('sql-command.json')) test(c.name, () => assert.equal(v.sqlCommand(c.sql), c.command));
});

describe('statement-at.json: consulta sob o cursor', () => {
  for (const c of S.load('statement-at.json').cases) {
    test(c.name, () => {
      const {text, pos} = S.cursorDoc(c.doc);
      const r = outcome(() => v.statementAt(v.doc(text), pos));
      if ('error' in c) return assert.equal(r.error, c.error);
      assert.equal(r.error, undefined);
      if (c.statement === null) return assert.equal(r.value, null);
      assert.equal(text.slice(r.value.from, r.value.to), c.statement);
      assert.equal(r.value.delimiter, c.delimiter);
    });
  }
});

describe('fold.json: recolhimento', () => {
  const spec = S.load('fold.json');
  test('limite de caracteres', () => assert.equal(v.MAX_AUTO_SQL, spec.limit));
  for (const c of spec.cases) {
    test(c.name, () => {
      const text = S.buildDoc(c.doc), d = v.doc(text), folds = [];
      for (let i = 1; i <= d.lines; i++) {
        const f = v.foldAt(d, d.line(i).from);
        if (f) folds.push({line: i, hidden: text.slice(f.from, f.to)});
      }
      assert.deepEqual(folds, c.folds);
    });
  }
});

describe('danger.json: confirmação de comando perigoso', () => {
  for (const c of S.load('danger.json')) {
    test(c.name, () => {
      const r = outcome(() => v.danger(c.sql) ?? null);
      if ('error' in c) assert.equal(r.error, c.error);
      else assert.deepEqual(r, {value: c.danger});
    });
  }
});

describe('format.json: formatador', () => {
  const keep = s => v.SqlFormat.lex(s).filter(t => t.type !== 'word').map(t => t.v);
  for (const c of S.load('format.json')) {
    test(c.name, () => {
      const out = v.SqlFormat.format(c.input);
      assert.equal(out, c.output);
      if (c.idempotent !== false) assert.equal(v.SqlFormat.format(out), out, 'formatar duas vezes dá o mesmo resultado');
      if (c.keeps_tokens !== false) assert.deepEqual(keep(out), keep(c.input), 'textos, identificadores e comentários não mudam');
    });
  }
});

describe('plan-core.json: leitura do plano e diagnósticos', () => {
  const spec = S.load('plan-core.json'), C = v.PlanCore;
  test('tipos de acesso: cor e nomes', () => {
    for (const [k, a] of Object.entries(spec.access))
      assert.deepEqual({color: C.ACC[k]?.c, en: C.ACC[k]?.en, pt: C.ACC[k]?.pt, hint: C.ACC[k]?.hint}, a, k);
    assert.deepEqual(Object.keys(C.ACC).sort(), Object.keys(spec.access).sort());
  });
  test('cor por % do custo', () => { for (const [p, color] of spec.heat) assert.equal(S.cssColor(C.heat(p)), color, String(p)); });
  test('números do plano', () => { for (const [i, o] of spec.num) assert.equal(C.num(i), o, JSON.stringify(i)); });
  test('números em pt-BR', () => { for (const [i, o] of spec.fmtN) assert.equal(C.fmtN(i), o, String(i)); });
  test('porcentagens', () => { for (const [i, o] of spec.pctS) assert.equal(C.pctS(i), o, String(i)); });
  test('condições sem banco', () => { for (const [i, o] of spec.cleanCond) assert.equal(C.cleanCond(i) ?? null, o, String(i)); });
  for (const c of spec.cases) {
    test(c.name, () => {
      const r = outcome(() => S.planModel(c));
      if ('error' in c) return assert.equal(r.error, c.error);
      assert.deepEqual(r.value, {total: c.total, nodes: c.nodes, insights: c.insights});
    });
  }
});

describe('plan-rewrite.json: reescritas e conselhos', () => {
  const spec = S.load('plan-rewrite.json');
  for (const c of spec.rewrites) test(c.name, () => assert.deepEqual(S.rewriteResult(c), c.expect));
  for (const c of spec.advice) test('conselho: ' + c.name, () => assert.deepEqual(S.adviceResult(c), c.expect));
});

describe('autocomplete.json: sugestões do editor', () => {
  const spec = S.load('autocomplete.json');
  for (const c of spec.cases) test(c.name, () => assert.deepEqual(S.acResult(spec.schema, c.doc, c.force), c.expect));
});
