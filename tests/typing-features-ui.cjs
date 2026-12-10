const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const read = file => fs.readFileSync(path.join(__dirname, '..', file), 'utf8');
const html = read('dist/index.html');
const script = read('dist/typing-features.js');
assert.match(html, /<script src="typing-features.js" defer>/);
const nodes = new Map([...html.matchAll(/id="([^"]+)"/g)].map(([, id]) =>
  [id, { value: '', hidden: true, querySelectorAll: () => [] }]));
const get = id => nodes.get(id);
const calls = [];
let fail = false;
async function invoke(command, args) {
  calls.push({command, args});
  switch (command) {
    case 'grammar_model_status': return {installed:true, enabled:true, size:383928364};
    case 'fuzzy_pinyin_get': return [false,true,false,true,false,true];
    case 'hotwords_status': return {version:'old',entries:7};
    case 'hotwords_check_update': return {version:'new',url:'https://example.test/package',sha256:'a'.repeat(64)};
    case 'hotwords_update_from_archive': if (fail) throw Error('SHA-256 校验失败');
  }
}
async function main() {
  const window = {__TAURI__:{core:{invoke}}};
  const document = {getElementById:get};
  vm.runInNewContext(script, {document, window:{...window, QiwoAndroid:{}}});
  assert.equal(get('typingFeatures').hidden, true);
  vm.runInNewContext(script, {document, window});
  assert.equal(get('typingFeatures').hidden, false);
  assert.equal(calls.length, 0);
  get('typingFeatures').open = true;
  await get('typingFeatures').ontoggle();
  assert.deepEqual(calls.map(c => c.command), ['grammar_model_status','fuzzy_pinyin_get','hotwords_status']);
  assert.match(get('hotState').textContent,/7 条/);
  get('fuzzy0').checked = true;
  await get('fuzzySave').onclick();
  assert.deepEqual(Array.from(calls[3].args.options),[true,true,false,true,false,true]);
  get('grammarMirror').value = 'https://mirror.test/';
  get('grammarPath').value = '/local/model.gram';
  for (const id of ['grammarDownload','grammarImport','grammarRemove','hotCheck','hotImport'])
    await get(id).onclick();
  const args = command => calls.find(c => c.command === command).args;
  assert.equal(args('grammar_model_install_online').mirrorPrefix,'https://mirror.test/');
  assert.equal(args('grammar_model_import_local').expectedSha256,null);
  assert.equal(args('hotwords_update_from_archive').expectedSha256,'a'.repeat(64));
  assert.equal(args('hotwords_update_from_archive').urlOrLocalPath,'https://example.test/package');
  fail = true;
  await get('hotImport').onclick();
  assert.match(get('typingMessage').textContent,/SHA-256/);
  assert.equal(get('fuzzySave').disabled,false);
  console.log('PASS: desktop typing controls, offline status, six options, verified update and import error recovery');
}
main().catch(error => { console.error(error); process.exitCode = 1; });
