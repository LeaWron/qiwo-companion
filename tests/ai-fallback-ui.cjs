const assert = require('node:assert/strict');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');
const read = name => fs.readFileSync(path.join(__dirname, '../dist', name), 'utf8');
const html = read('index.html');
const script = read('ai-fallback.js');
assert.match(html, /id="aiKey" type="password"/);
assert.match(html, /<script src="ai-fallback.js" defer>/);
const nodes = new Map([...html.matchAll(/id="(ai\w+)"/g)].map(([, id]) => [id, {}]));
const get = id => nodes.get(id);
async function test() {
  const calls = [];
  let cfg = {enabled:false, has_api_key:true, provider_preset:'ollama', timeout_ms:1500,
    auto_long_sentence:false, auto_min_length:12, auto_debounce_ms:250, model:'local',
    base_url:'http://127.0.0.1:11434/v1'};
  const invoke = async (name, args) => {
    calls.push(name);
    if (name === 'ai_fallback_get_config') return cfg;
    if (name === 'ai_fallback_save_config') {
      assert.equal(args.config.api_key, '');
      cfg = {...args.config, has_api_key:true};
    }
  };
  const window = {__TAURI__:{core:{invoke}}};
  const document = {getElementById:get};
  vm.runInNewContext(script, {window:{...window, QiwoAndroid:{}},document});
  assert.equal(get('aiSave').onclick,undefined);
  vm.runInNewContext(script, {window,document});
  assert.equal(calls.length,0);
  get('aiSettings').open = true;
  await get('aiSettings').ontoggle();
  assert.deepEqual(calls,['ai_fallback_get_config']);
  assert.equal(get('aiEnabled').checked,false);
  assert.equal(get('aiAuto').checked,false);
  assert.equal(get('aiTest').disabled,true);
  assert.equal(get('aiKey').value,'');
  get('aiPreset').value='openai_compatible';
  get('aiPreset').onchange();
  assert.equal(get('aiModel').value,'gpt-4o-mini');
  assert.equal(calls.length,1);
  get('aiEnabled').checked=true;
  get('aiAuto').checked=true;
  await get('aiSave').onclick();
  assert.match(html,/保存后可关闭助手，输入法将直接调用模型/);
  assert.match(get('aiStatus').textContent,/可关闭助手/);
  assert.equal(cfg.auto_long_sentence,true);
  assert.equal(cfg.timeout_ms,1500);
  assert.equal(get('aiTest').disabled,false);
  await get('aiTest').onclick();
  assert.equal(calls.at(-1),'ai_fallback_test_connection');
  assert.equal(get('aiKey').value,'');
  console.log('PASS: optional desktop AI settings, offline defaults, presets, masked key and explicit connection test');
}
test().catch(e => {console.error(e);process.exitCode=1;});
