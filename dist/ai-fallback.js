(() => {
  if (!window.__TAURI__ || window.QiwoAndroid) return;
  const invoke = window.__TAURI__.core.invoke;
  const el = id => document.getElementById(id);
  const fields = el('aiFields');
  let busy = false;
  let loaded = false;
  async function run(fn) {
    if (busy) return;
    busy = fields.disabled = true;
    try { el('aiStatus').textContent = await fn() || ''; }
    catch (e) { el('aiStatus').textContent = String(e); }
    finally { busy = false; fields.disabled = !loaded; }
  }
  async function load() {
    const c = await invoke("ai_fallback_get_config");
    el('aiEnabled').checked = c.enabled;
    el('aiPreset').value = c.provider_preset;
    el('aiBase').value = c.base_url;
    el('aiModel').value = c.model;
    el('aiKey').value = '';
    el('aiKey').placeholder = c.has_api_key ? '已保存，留空保留' : '本地接口可留空';
    el('aiTimeout').value = c.timeout_ms;
    el('aiAuto').checked = c.auto_long_sentence;
    el('aiMin').value = c.auto_min_length;
    el('aiDelay').value = c.auto_debounce_ms;
    el('aiTest').disabled = !c.enabled;
    loaded = true;
    return c.startup_error;
  }
  el('aiSettings').ontoggle = () => {
    if (el('aiSettings').open && !loaded) return run(load);
  };
  el('aiPreset').onchange = () => {
    const local = el('aiPreset').value === 'ollama';
    el('aiBase').value = local ? 'http://127.0.0.1:11434/v1' : 'https://api.openai.com/v1';
    el('aiModel').value = local ? 'qwen2.5:1.5b' : 'gpt-4o-mini';
    el('aiKey').value = '';
  };
  el('aiSave').onclick = () => run(async () => {
    const config = {
      enabled: el('aiEnabled').checked, provider_preset: el('aiPreset').value,
      base_url: el('aiBase').value.trim(), model: el('aiModel').value.trim(),
      api_key: el('aiKey').value, timeout_ms: Number(el('aiTimeout').value),
      auto_long_sentence: el('aiAuto').checked, auto_min_length: Number(el('aiMin').value),
      auto_debounce_ms: Number(el('aiDelay').value)
    };
    let notice;
    try { notice = await invoke("ai_fallback_save_config", {config}); }
    finally { el('aiKey').value = ''; }
    await load();
    return notice || 'AI 设置已保存';
  });
  el('aiTest').onclick = () => run(async () => {
    await invoke("ai_fallback_test_connection");
    return '接口已返回有效候选';
  });
})();
