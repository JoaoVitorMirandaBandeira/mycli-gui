// Carrega as regras da v1 direto do my-gui/index.html, sem DOM, para os testes rodarem as
// fixtures de tests/spec/ contra o código que vai para os usuários.
const {readFileSync} = require('node:fs');
const {join} = require('node:path');

const html = readFileSync(join(__dirname, '../my-gui/index.html'), 'utf8');

function section(start, end) {
  const a = html.indexOf(start), b = html.indexOf(end, a + start.length);
  if (a < 0 || b < 0) throw new Error(`trecho não encontrado no index.html: ${start} … ${end}`);
  return html.slice(a, b);
}

const bundleStart = html.indexOf('<!-- BEGIN SQL EDITOR BUNDLE -->');
const bundle = html.slice(html.indexOf('<script>', bundleStart) + '<script>'.length,
  html.indexOf('</script>', bundleStart));
const {EditorState} = new Function(bundle + '\nreturn SqlEditor;')();

const editorSql = section('/* ---------- editor SQL ---------- */', '/* ---------- CodeMirror ---------- */');
const dangerSrc = section('function danger(', 'async function run(');
const autocomplete = section('/* ---------- editor: autocomplete ---------- */', '/* ---------- gerenciar conexões ---------- */');
const formatSrc = section('/* ---------- formatar SQL', '/* ---------- plano de execução: núcleo');
const planSrc = section('/* ---------- plano de execução: núcleo', '/* ---------- plano de execução: visual');

const editor = new Function(editorSql + dangerSrc +
  '\nreturn {sqlStatements,sqlCommand,statementAt,foldAt,danger,MAX_AUTO_SQL,SqlParseError};')();
const {SqlFormat, PlanCore, PlanRewrite} = new Function(formatSrc + planSrc +
  '\nreturn {SqlFormat,PlanCore,PlanRewrite};')();

// O autocomplete lê o estado global S (conexão, banco, tabelas) e um cache de colunas que o app
// preenche pela API. Aqui o schema inteiro já está carregado, então nada é pedido ao servidor.
function autocompleteWith(schema) {
  const S = {alias: 'fixture', db: schema.db, dbs: schema.dbs, tables: schema.tables[schema.db] || []};
  const noApi = () => { throw new Error('o autocomplete pediu dados fora do schema da fixture'); };
  const $ = () => ({addEventListener() {}});
  const {acCandidates} = new Function('S', 'api', 'editor', '$', 'esc',
    editorSql + autocomplete + '\nreturn {acCandidates};')(S, noApi, {hasFocus: false}, $, String);
  for (const db of schema.dbs) {
    const cols = {};
    for (const [table, list] of Object.entries(schema.columns[db] || {})) cols[table] = list;
    S.cache[S.alias + '|' + db] = {cols, pend: new Set(), names: null, fks: {}, tables: schema.tables[db] || []};
  }
  return acCandidates;
}

const doc = text => EditorState.create({doc: text}).doc;

module.exports = {html, EditorState, doc, ...editor, SqlFormat, PlanCore, PlanRewrite, autocompleteWith};
