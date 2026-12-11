const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(require('node:path').join(__dirname, '../dist/index.html'), 'utf8');

class Node {
  constructor() { this.value = ''; this.children = []; this.disabled = false; this.hidden = false; }
  set value(input) { this.input = String(input); }
  get value() { return this.input || ''; }
  set textContent(value) { this.text = value; this.children = []; }
  get textContent() { return this.text || ''; }
  appendChild(node) { this.children.push(node); }
  replaceChildren() { this.children = []; }
  querySelectorAll() { return []; }
}

async function scenario({ ok, restartRequired }) {
  const nodes = new Map([...html.matchAll(/id="([^"]+)"/g)].map(m => [m[1], new Node()]));
  const sub = new Node(), heading = new Node(), calls = [];
  let poll, complete, engineAvailable = true;
  let state = { state: 'idle', startedAt: 0, version: '0.1.3', restartRequired: false };
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'frontend_info') return { frontend: 'fcitx5-rime', syncApplySupported:true,cleanupSupported: true, systemInstall: true,
      companionVersion: '0.1.12', packageVersion: '0.1.2', version: 'Rime', userDir: '/fixture/rime', configFile: '/fixture/config', deviceId: 'fixture' };
    if (name === 'load_config') return { serverUrl: '', remotePath: '', username: '', password: '', deviceId: 'fixture', autoSyncMinutes: 0 };
    if (name === 'fcitx_status') {
      assert(engineAvailable, 'native polling must pause while the engine is stopped');
      return { state: 'idle', error: '' };
    }
    if (name === 'startup_action') return '';
    if (name === 'check_update') return { ok: true, text: '发现新版本 0.1.3', canInstall: true, imeVersion: '0.1.3' };
    if (name === 'install_ime_update') {
      assert.equal(args.version, '0.1.3');
      engineAvailable = !restartRequired;
      return new Promise(resolve => { complete = resolve; });
    }
    if (name === 'fcitx_update_status') return { ...state };
    if (name === 'restart_fcitx_assistant') return;
    throw new Error('Unexpected command ' + name);
  };
  const context = vm.createContext({ window: { __TAURI__: { core: { invoke } } },
    document: { addEventListener() {}, getElementById: id => nodes.get(id), querySelector: s => s === '.sub' ? sub : heading,
      createElement: () => new Node(), createTextNode: text => ({ textContent: text }) },
    clearTimeout(){},setTimeout: fn => { poll = fn; } });
  vm.runInContext(fs.readFileSync(require('node:path').join(__dirname, '../dist/app.js'), 'utf8'), context);
  await new Promise(setImmediate);
  assert.match(sub.textContent, /齐我助手 0\.1\.12 · Fcitx5 0\.1\.2/);
  assert.equal(calls.filter(([name]) => name === 'check_update').length, 1, 'installed settings automatically check updates');
  let button = nodes.get('status').children.find(n => n.textContent === '更新输入法');
  assert(button);
  nodes.get('serverUrl').value = 'https://unsaved.invalid';
  await button.onclick();
  assert.equal(calls.some(([name]) => name === 'install_ime_update'), false);
  assert.match(nodes.get('status').textContent, /未保存/);
  nodes.get('serverUrl').value = '';
  await nodes.get('checkUpdate').onclick();
  button = nodes.get('status').children.find(n => n.textContent === '更新输入法');
  const install = button.onclick();
  await new Promise(setImmediate);
  assert.equal(nodes.get('sync').disabled, true);
  assert.equal(nodes.get('checkUpdate').disabled, true);
  const prior = nodes.get('status').textContent;
  state = { ...state, state: 'downloading', text: 'stale progress', startedAt: 0 };
  await poll();
  assert.equal(nodes.get('status').textContent, prior);
  state = { ...state, state: 'installing', text: '请完成系统授权', startedAt: Date.now() + 1 };
  await poll();
  assert.equal(nodes.get('status').textContent, state.text);
  state = { ...state, state: ok ? 'succeeded' : 'failed', ok, restartRequired, text: ok ? '更新完成' : '安装已取消，输入法已恢复' };
  complete({ ok, text: state.text });
  await install;
  assert.equal(calls.filter(([name]) => name === 'restart_fcitx_assistant').length, restartRequired ? 1 : 0);
  if (!restartRequired) {
    assert.equal(nodes.get('checkUpdate').disabled, false, 'failed download can be retried');
    assert.equal(button.disabled, false);
  }
}

(async () => {
  await scenario({ ok: true, restartRequired: true });
  await scenario({ ok: false, restartRequired: true });
  await scenario({ ok: false, restartRequired: false });
  console.log('PASS: installed auto-check, unsaved settings, progress, paused native polling, cancelled installation, restart and retry');
})().catch(error => { console.error(error); process.exitCode = 1; });

// A failed engine restart must still show the updater's recovery instructions.
(async () => {
  const nodes = new Map([...html.matchAll(/id="([^"]+)"/g)].map(m => [m[1], new Node()]));
  const invoke = async name => {
    if (name === 'frontend_info') throw new Error('daemon unavailable');
    if (name === 'startup_action') return 'update-result';
    if (name === 'fcitx_update_status') return { ok: false, text: '输入法恢复失败，词库备份已保留' };
    throw new Error('Unexpected command: ' + name);
  };
  const context = vm.createContext({ window: { __TAURI__: { core: { invoke } } },
    document: { addEventListener() {}, getElementById: id => nodes.get(id) }, setTimeout() {} });
  vm.runInContext(fs.readFileSync(require('node:path').join(__dirname, '../dist/app.js'), 'utf8'), context);
  await new Promise(setImmediate);
  assert.match(nodes.get('status').textContent, /恢复失败.*备份/);
})().catch(error => { console.error(error); process.exitCode = 1; });

// The macOS installer delegates to Sparkle and does not poll the Linux helper.
(async () => {
  const nodes = new Map([...html.matchAll(/id="([^"]+)"/g)].map(m => [m[1], new Node()]));
  const calls = [];
  const invoke = async (name, args) => {
    calls.push(name);
    if (name === 'frontend_info') return {frontend: 'platform-default', imeVersion: '0.1.7'};
    if (name === 'load_config') return {};
    if (name === 'startup_action') return '';
    if (name === 'check_update') return {ok: true, canInstall: true, imeVersion: '0.1.8'};
    if (name === 'install_ime_update') {
      assert.equal(args.version, '0.1.8');
      assert.match(nodes.get('status').textContent, /正在启动输入法更新程序/);
      return {ok: true, text: '已唤起齐我输入法更新窗口，请按弹窗提示完成升级'};
    }
    throw Error('Unexpected command: ' + name);
  };
  const context = vm.createContext({window: {__TAURI__: {core: {invoke}}},
    document: { addEventListener() {},getElementById: id => nodes.get(id), querySelector: () => new Node(),
      createElement: () => new Node(), createTextNode: text => ({textContent: text})}, setTimeout() {}});
  vm.runInContext(fs.readFileSync(require('node:path').join(__dirname, '../dist/app.js'), 'utf8'), context);
  await new Promise(setImmediate);
  await nodes.get('checkUpdate').onclick();
  await nodes.get('status').children.find(n => n.textContent === '更新输入法').onclick();
  assert.match(nodes.get('status').textContent, /已唤起.*更新窗口/);
  assert(!calls.includes('fcitx_update_status') && !calls.includes('restart_fcitx_assistant'));
})().catch(error => { console.error(error); process.exitCode = 1; });
