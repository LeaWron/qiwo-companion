// Run the shipped UI script with a minimal DOM and a controlled Tauri bridge.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(require('node:path').join(__dirname, '../dist/index.html'), 'utf8');
const script = fs.readFileSync(require('node:path').join(__dirname, '../dist/app.js'), 'utf8');
function element(tagName) {
  return { tagName, setAttribute(name, value) { this[name] = value; }, value: '', textContent: '', children: [], hidden: false, disabled: false,
    appendChild(node) { this.children.push(node); }, replaceChildren(...nodes) { this.children = nodes; } };
}
function fixture(complete = true) {
  const path = 'sync/old/<img src=x onerror=alert(1)>.userdb.txt';
  return { scannedAt: '2026-09-25T00:00:00Z', currentDeviceId: 'current', remoteStatus: 'ok', manifestStatus: 'ok',
    localComplete: true, remoteComplete: complete, localBytes: 3, remoteBytes: 9, unknownRemoteSizes: 0,
    warnings: complete ? [] : ['远端结果不完整'],
    devices: [{ id: 'current', isCurrent: true, fileCount: 0, localBytes: 0, remoteBytes: 0, unknownRemoteSizes: 0, latestFileModifiedAt: null, lastSyncAt: null },
      { id: 'old', isCurrent: false, fileCount: 1, localBytes: 0, remoteBytes: 9, unknownRemoteSizes: 0, latestFileModifiedAt: null, lastSyncAt: null }],
    files: [{ path, category: 'snapshot', deviceId: 'old', local: null, remote: {size: 9, modifiedAt: null}, tracked: false, issues: ['untracked'] },
      { path: 'custom_phrase.txt', category: 'phrase', deviceId: null, local: {size: 3, modifiedAt: null}, remote: null, tracked: false, issues: [] }] };
}
(async () => {
  const nodes = new Map([...html.matchAll(/id="([^"]+)"/g)].map(m => [m[1], element()]));
  const node = id => nodes.get(id);
  const calls = [];
  let response = fixture(), pending;
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'frontend_info') return { frontend: 'fcitx5-rime', syncApplySupported:true,cleanupSupported: true, userDir: '/fixture', deviceId: 'current' };
    if (name === 'load_config') return {serverUrl: 'https://saved.test', remotePath: 'dav', username: 'user', password: 'secret', deviceId: 'current'};
    if (name === 'startup_action') return '';
    if (name === 'fcitx_status') return {state:'idle'};
    if (name === 'preview_sync_cleanup') return {id:'a'.repeat(64),plan:{files:{[fixture().files[0].path]:{remote:{size:9},local:null}}},backupPath:'/fixture/.qiwo-sync/cleanup-backups/fixture'};
    if (name === 'inspect_sync_content') {
      if (pending) return new Promise(resolve => { pending = resolve; });
      if (response instanceof Error) throw response;
      return response;
    }
  };
  const context = vm.createContext({clearTimeout(){},setTimeout:()=>{},window: {__TAURI__: {core: {invoke}}}, document: { addEventListener() {},
    getElementById: node, querySelector: () => element(), createElement: element,
  }});
  vm.runInContext(script, context);
  await new Promise(setImmediate);
  assert.equal(node('inspectContent').disabled, false);
  node('serverUrl').value = 'https://unsaved.test';
  await node('inspectContent').onclick();
  assert.equal(calls.find(([n]) => n === 'inspect_sync_content')[1].config.serverUrl, 'https://saved.test');
  assert.equal(calls.filter(([n]) => ['save_config','run_sync','redeploy'].includes(n)).length, 0);
  assert.equal(node('contentResults').hidden, false);
  assert.match(node('contentStatus').textContent, /扫描完成/);
  assert.equal(node('contentFiles').children.length, 2);
  assert.equal(node('contentFiles').children[0].children.find(c => c.tagName === 'strong').textContent, fixture().files[0].path, 'hostile names remain literal text');
  const check = node('contentFiles').children[0].children.find(c => c.type === 'checkbox');
  check.checked = true; check.onchange();
  assert.equal(node('previewCleanup').disabled, false);
  await node('previewCleanup').onclick();
  assert.match(node('cleanupDetails').textContent, /拟清理/);
  assert.equal(node('cleanupPaths').children[0].textContent, fixture().files[0].path);
  assert.equal(calls.filter(([n]) => ['save_config','run_sync','redeploy'].includes(n)).length, 0);
  assert.equal(node('contentDevices').children[0].children.some(c => c.tagName === 'button'), false, 'current device cannot be cleaned');
  await node('contentDevices').children[1].children.find(c => c.tagName === 'button').onclick();
  assert.equal(calls.filter(([n]) => n === 'preview_sync_cleanup').at(-1)[1].selection.deviceId, 'old');
  node('closeCleanupPreview').onclick();
  assert.equal(node('cleanupPreview').hidden, true);
  node('contentIssueFilter').value = 'untracked'; node('contentIssueFilter').oninput();
  assert.equal(node('contentFiles').children.length, 1);
  node('contentIssueFilter').value = 'local-only'; node('contentIssueFilter').oninput();
  assert.equal(node('contentFiles').children.length, 1);
  response = fixture(false); await node('inspectContent').onclick();
  assert.match(node('contentStatus').textContent, /不完整/);
  assert.equal(node('contentFiles').children.length, 0, 'incomplete remote results cannot establish local-only');
  response = fixture(); await node('inspectContent').onclick();
  node('contentIssueFilter').value = ''; node('contentDeviceFilter').value = 'id:old'; node('contentDeviceFilter').oninput();
  assert.equal(node('contentFiles').children.length, 1);
  node('contentSearch').value = 'no-match'; node('contentSearch').oninput();
  assert.equal(node('contentFiles').children.length, 0);
  response = new Error('fixture connection failure'); await node('inspectContent').onclick();
  assert.match(node('contentStatus').textContent, /扫描失败/);
  assert.equal(node('contentResults').hidden, true);
  assert.equal(node('inspectContent').disabled, false, 'failure remains retryable');
  pending = true;
  const scan = node('inspectContent').onclick();
  await new Promise(setImmediate);
  assert.equal(node('inspectContent').disabled, true);
  await node('inspectContent').onclick();
  await node('save').onclick();
  pending(fixture()); await scan;
  assert.equal(node('contentResults').hidden, true, 'a result from old settings must not become current');
  assert.match(node('contentStatus').textContent, /配置已更新/);
  console.log('PASS: content inventory read-only routing, saved settings, rendering, filters, partial/failure states, and stale scan protection');
})().catch(error => { console.error(error); process.exitCode = 1; });
