(() => {
  if (!window.__TAURI__ || window.QiwoAndroid) return;
  const invoke = window.__TAURI__.core.invoke;
  const get = id => document.getElementById(id);
  const selected = new Set();
  let packs = [];
  let busy = false;
  const value = id => get(id).value.trim() || null;

  function eligible(install) {
    return packs.filter(p => selected.has(p.id) && (install ? !(p.enabled && p.complete) : p.installed)).map(p => p.id);
  }
  function buttons() {
    get('optionalInstall').disabled = !eligible(true).length;
    get('optionalRemove').disabled = !eligible(false).length;
  }
  function button(text, run) {
    const el = document.createElement('button');
    el.className = 'secondary';
    el.textContent = text;
    el.onclick = run;
    return el;
  }
  async function refresh() {
    packs = await invoke("optional_dicts_list");
    const rows = get('optionalRows');
    rows.replaceChildren();
    for (const p of packs) {
      const section = document.createElement('section');
      const label = document.createElement('label');
      const box = document.createElement('input');
      box.type = 'checkbox';
      box.className = 'cleanup-select';
      box.checked = selected.has(p.id);
      box.onchange = () => {
        if (box.checked) selected.add(p.id); else selected.delete(p.id);
        buttons();
      };
      label.append(box, document.createTextNode(p.name));
      const info = document.createElement('p');
      info.className = 'hint';
      const status = p.installed ? (p.needs_schema_update ? '请更新输入方案并部署' : p.enabled ? '已挂载' : '待修复') + `（${p.installed_files} 份）` : '未安装';
      info.textContent = `${p.description} · ${p.entries.toLocaleString()} 条 · ${(p.size / 1048576).toLocaleString(undefined, {maximumFractionDigits: 2})} MiB · ${status}`;
      const actions = document.createElement('div');
      actions.className = 'row';
      actions.appendChild(button(p.enabled ? '重新安装' : '安装', () => change(() =>
        invoke("optional_dicts_install", {packId:p.id, mirrorPrefix:value('optionalMirror')}))));
      actions.appendChild(button('导入', () => change(() => {
        const source = value('optionalSource');
        if (!source) throw Error('请先填写本地文件路径或领域包 URL');
        return invoke("optional_dicts_install", {packId:p.id, urlOrLocalPath:source,
          expectedSha256:value('optionalHash'), mirrorPrefix:value('optionalMirror')});
      })));
      if (p.installed) actions.appendChild(button('卸载', () =>
        change(() => invoke("optional_dicts_uninstall", {packId:p.id}))));
      section.append(label, info, actions);
      rows.appendChild(section);
    }
    buttons();
  }
  async function run(fn) {
    if (busy) return;
    busy = get('optionalFields').disabled = true;
    get('optionalStatus').textContent = '处理中…';
    try { get('optionalStatus').textContent = await fn() || ''; }
    catch (error) { get('optionalStatus').textContent = String(error); }
    finally { busy = get('optionalFields').disabled = false; }
  }
  function change(action) {
    return run(async () => {
      try { await action(); } catch (error) { await refresh().catch(() => {}); throw error; }
      await refresh();
      return '词库已更新并重新部署';
    });
  }
  function batch(install) {
    const packIds = eligible(install);
    if (packIds.length) return change(() => invoke("optional_dicts_apply", {
      packIds, install, mirrorPrefix:value('optionalMirror')
    }));
  }
  get('optionalInstall').onclick = () => batch(true);
  get('optionalRemove').onclick = () => batch(false);
  get('optionalDicts').ontoggle = () => {
    if (get('optionalDicts').open) return run(refresh);
  };
})();
