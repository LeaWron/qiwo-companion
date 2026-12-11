const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const read = file => fs.readFileSync(path.join(__dirname, '../dist', file), 'utf8');
const html = read('index.html');
assert.match(html, /<script src="optional-dicts.js" defer>/);
class Element {
  constructor() { this.children = []; this.value = ''; }
  append(...nodes) { this.children.push(...nodes); }
  appendChild(node) { this.append(node); }
  replaceChildren() { this.children = []; }
}
const nodes = new Map([...html.matchAll(/id="(optional\w+)"/g)].map(([,id]) => [id, new Element()]));
const get = id => nodes.get(id);
async function main() {
  const calls = [];
  const packs = ['food','game'].map(id => ({id,name:id,description:'领域',entries:150,size:4096,installed:false,enabled:false}));
  async function invoke(name, args) {
    calls.push([name, args]);
    if (name === 'optional_dicts_list') return packs;
    if (name === 'optional_dicts_apply') for (const p of packs) {
      p.enabled = p.complete = p.installed = args.install;
      p.installed_files = 1;
    }
    if (name === 'optional_dicts_install' && args.urlOrLocalPath) throw Error('SHA-256 校验失败');
  }
  const window = {__TAURI__:{core:{invoke}}};
  const document = {getElementById:get, createElement:() => new Element(), createTextNode:s => s};
  const script = read('optional-dicts.js');
  vm.runInNewContext(script,{window:{...window,QiwoAndroid:{}},document});
  assert.equal(get('optionalDicts').ontoggle, undefined);
  vm.runInNewContext(script,{window,document});
  assert.equal(calls.length,0);
  get('optionalDicts').open = true;
  await get('optionalDicts').ontoggle();
  assert.deepEqual(calls.map(([name]) => name), ['optional_dicts_list']);
  for (const row of get('optionalRows').children) {
    const box = row.children[0].children[0];
    box.checked = true; box.onchange();
  }
  get('optionalMirror').value = 'https://mirror.example/';
  await get('optionalInstall').onclick();
  assert.equal(calls[1][0], 'optional_dicts_apply');
  assert.deepEqual(Array.from(calls[1][1].packIds), ['food','game']);
  assert.equal(calls[1][1].mirrorPrefix, 'https://mirror.example/');
  assert.equal(get('optionalRemove').disabled,false);
  get('optionalSource').value = '/local/food.tar.gz';
  await get('optionalRows').children[0].children[2].children[1].onclick();
  assert.equal(calls.at(-2)[1].urlOrLocalPath,'/local/food.tar.gz');
  assert.match(get('optionalStatus').textContent,/SHA-256/);
  await get('optionalRemove').onclick();
  assert.equal(calls.at(-2)[1].install,false);
  assert.equal(get('optionalFields').disabled,false);
  console.log('PASS: offline optional catalog, desktop scope, batch selection, mirror, local import failure and uninstall');
}
main().catch(e => {console.error(e); process.exitCode=1;});
