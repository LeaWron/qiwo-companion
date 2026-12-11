// Exercise the shipped static UI's routing and async failure states without a webview.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(require('node:path').join(__dirname, '../dist/index.html'), 'utf8');
const script = fs.readFileSync(require('node:path').join(__dirname, '../dist/app.js'), 'utf8');

async function scenario(frontend, disconnect = false) {
  const nodes = new Map([...html.matchAll(/id="([^"]+)"/g)].map(m => [m[1], {
    value: '', hidden: false, disabled: false, appendChild() {}, textContent: '',
  }]));
  const sub = {}, heading = {}, calls = [];
  let visibility, delay;
  let state = 'idle', error = '', polling, holdPoll, nextStartState = 'network', deviceId = 'native-id';
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'frontend_info') {
      if (disconnect) throw new Error('instance unavailable');
      return { frontend, syncApplySupported:true,cleanupSupported: true, userDir: '/fixture/data', configFile: '/fixture/config', version: 'trial', deviceId };
    }
    if (name === 'load_config') return { serverUrl: 'http://127.0.0.1/dav', password: ' secret ', deviceId: 'native-id', autoSyncMinutes: 30 };
    if (name === 'save_config') { deviceId = args.config.deviceId.toLowerCase().replaceAll(' ', '-'); }
    if (name === 'fcitx_status') {
      const snapshot = { state, error };
      if (holdPoll) return new Promise(resolve => { holdPoll = () => resolve(snapshot); });
      return snapshot;
    }
    if (name === 'run_sync' || name === 'redeploy') {
      state = nextStartState; error = '';
      return { ok: true, text: '任务已交给 fcitx5，正在等待完成' };
    }
    if (name === 'fcitx_cancel') { state = 'cancelling'; return true; }
    if (name === 'probe') return { ok: true, text: '连接正常' };
    if (name === 'startup_action') return '';
  };
  const context = vm.createContext({ window: { __TAURI__: { core: { invoke } } },
    document: { addEventListener(name, fn) { if (name === 'visibilitychange') visibility = fn; }, getElementById: id => nodes.get(id), querySelector: selector => selector === '.sub' ? sub : heading },
    clearTimeout(){},setTimeout: (fn, ms) => { polling = fn; delay = ms; } });
  vm.runInContext(script, context);
  await new Promise(setImmediate);
  const node = id => nodes.get(id);
  if (disconnect) {
    assert.equal(node('sync').disabled, true);
    assert.equal(calls.some(([name]) => name === 'load_config'), false);
    return;
  }
  assert.equal(node('sync').disabled, false);
  if (frontend === 'fcitx5-rime') {
    assert.equal(node('push').hidden, true);
    assert.equal(node('pull').disabled, true);
    assert.notEqual(node('deviceId').readOnly, true);
    assert.equal(node('autoSyncMinutes').hidden, false);
    assert.equal(node('autoSyncMinutes').value, '30');
    assert.match(node('locationPaths').textContent, /\/fixture\/config/);
    state = 'network'; await polling();
    assert.equal(node('save').disabled, true);
    assert.equal(node('redeploy').disabled, true);
    assert.equal(node('cancel').disabled, false);
    state = 'changing-device-id'; await polling();
    assert.equal(node('cancel').disabled, true);
    state = 'succeeded'; await polling();
    assert.equal(node('sync').disabled, false);
    assert.equal(node('cancel').disabled, true);
    node('deviceId').value = 'My Desktop';
    node('autoSyncMinutes').value = '15';
    await node('save').onclick();
    assert.equal(calls.find(([name]) => name === 'save_config')[1].config.autoSyncMinutes, 15);
    assert.equal(node('deviceId').value, 'my-desktop', 'show the actual Rime ID after saving');
  } else {
    assert.equal(node('push').hidden, false);
    assert.equal(node('push').disabled, false);
  }
  assert.equal(delay, 5000);
  context.document.hidden = true;
  visibility();
  const beforeHiddenPoll = calls.length;
  await polling();
  assert.equal(calls.length, beforeHiddenPoll);
  context.document.hidden = false;
  visibility();
  await new Promise(setImmediate);
  await node('sync').onclick();
  const [, args] = calls.find(([name]) => name === 'run_sync');
  assert.equal(args.mode, 'sync');
  assert.equal(args.config.password, ' secret ');
  if (frontend === 'fcitx5-rime') {
    assert.equal(delay, 600);
    assert.equal(node('status').className, '', 'accepted work must not show green success');
    state = 'succeeded'; await polling();
    assert.equal(node('status').textContent, '任务完成');
    assert.equal(node('status').className, 'ok');

    await node('redeploy').onclick();
    state = 'failed'; error = 'network-failed'; await polling();
    assert.match(node('status').textContent, /任务失败.*账号权限/);
    assert.equal(node('status').className, 'err');

    await node('sync').onclick();
    await node('cancel').onclick();
    state = 'cancelled'; await polling();
    assert.match(node('status').textContent, /任务已取消/);
    assert.equal(node('status').className, '');

    await node('sync').onclick();
    await node('probe').onclick();
    state = 'succeeded'; await polling();
    assert.equal(node('status').textContent, '连接正常', 'completion must not overwrite newer feedback');

    nextStartState = 'succeeded';
    await node('sync').onclick();
    assert.equal(node('status').textContent, '任务完成', 'handle completion before the first poll');

    holdPoll = true;
    const stale = polling(); // Captures the preceding task's success.
    nextStartState = 'network';
    await node('sync').onclick();
    holdPoll(); holdPoll = null;
    await stale;
    assert.match(node('status').textContent, /等待完成/, 'old success must not complete a new task');
    assert.equal(node('status').className, '');
    await polling();
    state = 'succeeded'; await polling();
    assert.equal(node('status').textContent, '任务完成');
  } else {
    assert.equal(node('status').className, 'ok', 'legacy synchronous result is unchanged');
  }
}
(async () => {
  await scenario('fcitx5-rime');
  await scenario('ibus-rime');
  await scenario('fcitx5-rime', true);
  console.log('PASS: fcitx/IBus routing; task success, failure, cancellation, fast completion and stale-poll handling; password and startup checks');
})().catch(error => { console.error(error); process.exitCode = 1; });
