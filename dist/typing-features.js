(() => {
  if (!window.__TAURI__ || window.QiwoAndroid) return;
  const invoke = window.__TAURI__.core.invoke;
  const get = id => document.getElementById(id);
  const panel = get('typingFeatures');
  const message = get('typingMessage');
  const choices = Array.from({length: 6}, (_, i) => get('fuzzy' + i));
  let busy = false;
  let fuzzyLoaded = false;
  let currentVersion;
  panel.hidden = false;

  async function refresh() {
    fuzzyLoaded = false;
    const [model, options, hot] = await Promise.all([
      invoke("grammar_model_status"), invoke("fuzzy_pinyin_get"), invoke("hotwords_status")
    ]);
    get('grammarState').textContent = model.installed
      ? `已安装 · ${model.size.toLocaleString()} 字节 · ${model.enabled ? '已启用' : '未启用'}`
      : '未安装万象模型';
    options.forEach((value, i) => { choices[i].checked = value; });
    fuzzyLoaded = true;
    currentVersion = hot.version;
    get('hotState').textContent = hot.version ? `${hot.version} · ${hot.entries} 条热词` : '尚未导入热词包';
  }
  async function run(action) {
    if (busy) return;
    busy = true;
    const fields = panel.querySelectorAll(':scope > fieldset');
    fields.forEach(field => { field.disabled = true; });
    message.textContent = '处理中…';
    try { message.textContent = await action() || ''; }
    catch (e) { message.textContent = String(e); }
    finally {
      fields.forEach(field => { field.disabled = false; });
      get('fuzzySave').disabled = !fuzzyLoaded;
      busy = false;
    }
  }
  panel.ontoggle = () => { if (panel.open) return run(refresh); };
  function change(id, action) {
    get(id).onclick = () => run(async () => {
      try { await action(); } catch (error) { await refresh().catch(() => {}); throw error; }
      await refresh();
      return '已保存并部署';
    });
  }
  const value = id => get(id).value.trim();
  change('grammarDownload', () => invoke("grammar_model_install_online", {mirrorPrefix:value('grammarMirror')}));
  change('grammarImport', () => invoke("grammar_model_import_local", {path:value('grammarPath'),expectedSha256:value('grammarHash') || null}));
  change('grammarRemove', () => invoke("grammar_model_uninstall"));
  change('fuzzySave', () => invoke("fuzzy_pinyin_set", {options:choices.map(box => box.checked)}));
  change('hotImport', () => invoke("hotwords_update_from_archive", {urlOrLocalPath:value('hotPath'),expectedSha256:value('hotHash')}));
  get('hotCheck').onclick = () => run(async () => {
    const offer = await invoke("hotwords_check_update");
    if (!offer) return '发布清单中暂无热词包';
    if (offer.version === currentVersion) return '已安装当前发布版本';
    get('hotPath').value = offer.url;
    get('hotHash').value = offer.sha256;
    return `发现版本 ${offer.version}，点击「更新 / 导入热词包」安装`;
  });
})();
