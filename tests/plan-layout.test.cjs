// Layout do diagrama do plano (PlanCore.layout): regra só da v1, fora das fixtures de tests/spec/,
// porque a v2 desenha com o próprio toolkit. O que vale para as duas é não haver nós sobrepostos.
const assert = require('node:assert/strict');
const {test} = require('node:test');
const {PlanCore: C} = require('./v1.cjs');
const S = require('./spec.cjs');

test('nós não se sobrepõem no layout', () => {
  for (const c of S.load('plan-core.json').cases.filter(c => !c.error)) {
    const P = C.layout(C.analyze({root: C.parse(typeof c.plan === 'string' ? S.load(`plans/${c.plan}.json`).plan : c.plan), alias: c.alias || {}}));
    const boxes = [];
    for (const n of P.nodes) {
      if (n.kind === 'nl') n._d.forEach(d => boxes.push([d.x - 20, d.y - 20, d.x + 20, d.y + 20]));
      else boxes.push([n.x - n.w / 2, n.y, n.x + n.w / 2, n.y + n.h]);
    }
    for (let a = 0; a < boxes.length; a++) for (let b = a + 1; b < boxes.length; b++) {
      const [p, q] = [boxes[a], boxes[b]];
      assert.ok(p[2] <= q[0] || q[2] <= p[0] || p[3] <= q[1] || q[3] <= p[1], `${c.name}: caixas ${a} e ${b} se sobrepõem`);
    }
    assert.ok(P.W > 0 && P.H > 0);
    assert.equal(P.frames.length, P.nodes.filter(n => n.frame).length);
  }
});
