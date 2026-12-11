window.qiwoAppStarted = true;
window.onerror = (msg) => {
  const el = document.getElementById("status");
  if (el) { el.textContent = "界面脚本错误：" + msg; el.className = "err"; }
};
const invoke = window.__QIWO_ASSISTANT__ ? window.__QIWO_ASSISTANT__.invoke : window.__TAURI__.core.invoke;
const $ = (id) => document.getElementById(id);
const FIELDS = ["serverUrl", "remotePath", "username", "password", "deviceId", "autoSyncMinutes"];

function readForm() {
  const config = {};
  for (const f of FIELDS) config[f] = f === "password" ? $(f).value : $(f).value.trim();
  config.autoSyncMinutes = Math.max(0, parseInt(config.autoSyncMinutes, 10) || 0);
  return config;
}

let statusRevision = 0;
let taskOwnsStatus = false;
function setStatus(text, ok) {
  statusRevision++;
  taskOwnsStatus = false;
  const el = $("status");
  el.textContent = text;
  el.className = ok === undefined ? "" : ok ? "ok" : "err";
}

function setTaskStatus(text, ok) {
  setStatus(text, ok);
  taskOwnsStatus = true; schedulePoll();
}

async function showTaskReply(summary) {
  await pollSyncPending();
  if ((fcitx || activeNativeId) && summary.ok) {
    // Acceptance is still pending work, not a successful completion.
    setTaskStatus(summary.text);
    await pollTask();
  } else {
    setStatus(summary.text, summary.ok);
  }
}

let fcitx = false;
let android = false;
let cleanupSupported = false;
let syncApplySupported = false;
let activeNativeId = null;
let pendingStateBusy = false;
let pendingFileSignature = "";
let cleanupReason = "";
let systemInstalled = false;
let ready = false;
let savedConfig = null;
let savedFormSnapshot = null;
let contentBusy = false;
let pollPending = false;
let updateBusy = false;
let updateStartedAt = 0;
let updateTarget = '';
let updateButton = null;
let nativeBusy = false;
let schedulePoll = () => {};
const ACTIONS = ["save", "probe", "sync", "push", "pull", "redeploy", "checkUpdate", "verifyDownload", "inspectContent", "mergePending", "deployPending", "applyAndroidSettings"];
for (const id of ACTIONS) $(id).disabled = true;
let hasPendingMerge = false, hasPendingDeploy = false;
function syncActionButtons() {
  for (const id of ACTIONS) {
    $(id).disabled = !ready || updateBusy || nativeBusy || cleanupBusy || contentBusy || !!activeNativeId ||
      (fcitx && ["push", "pull"].includes(id)) ||
      (!syncApplySupported && ["sync", "redeploy", "mergePending", "deployPending"].includes(id)) ||
      (id === "mergePending" && !hasPendingMerge) || (id === "deployPending" && !hasPendingDeploy);
  }
}
const stages = { idle: "尚未开始", management: "正在执行同步内容管理", "preparing-import": "正在核对导入范围", checking: "检查配置", exporting: "导出词典",
  network: "与 WebDAV 同步中，可以继续输入", "waiting-for-idle": "请完成当前组词，随后合并词典",
  merging: "合并词典", deploying: "重新部署", "changing-device-id": "正在修改设备 ID 并重新加载输入法", succeeded: "任务完成", failed: "任务失败",
  updating: "正在安装输入法更新", cancelling: "正在取消", cancelled: "任务已取消（已传输的文件不会回滚）" };
const errors = { "invalid-settings": "请检查账号配置和文件权限", "network-failed": "请检查网络、地址及账号权限",
  "not-configured": "请先保存配置", "composing": "请先完成当前输入", "helper-unavailable": "找不到同步组件",
  "unsupported-sync-directory": "暂不支持自定义同步目录", "network-timeout": "网络同步超时" };
const nativePhases = {
  "waiting-export": "等待输入空闲后导出本机词库（至少 5 秒无输入）", exporting: "正在导出本机词库",
  network: "后台进行 WebDAV 同步，可以正常输入", management: "正在清理同步残留，已开始的文件写入会安全结束", "waiting-merge": "等待输入空闲后合并词库（至少 5 秒无输入）",
  merging: "正在合并词库，等待原生写入安全结束", "waiting-deploy": "等待输入空闲后部署", deploying: "正在部署配置与词典",
  succeeded: "任务处理完成", failed: "任务未全部完成，请查看各阶段结果", cancelled: "任务已取消，已下载内容及待处理记录已保留", interrupted: "任务因输入法退出而中断，已下载内容及待处理记录已保留"
};
async function pollSyncPending() {
  if (document.hidden || !ready || !syncApplySupported || updateBusy || pendingStateBusy) return;
  pendingStateBusy = true;
  const revision = statusRevision;
  try {
    const state = await invoke("sync_pending_state");
    if (!state) return;
    const merge = state.pendingMerge || [], deploy = state.pendingDeploy || [], unknown = state.unknown || [];
    const count = files => new Set(files.map(file => file.path)).size;
    const task = state.nativeTask;
    const busy = !!task && !["succeeded", "failed", "cancelled", "interrupted"].includes(task.phase);
    const activityChanged = !!activeNativeId !== busy;
    activeNativeId = busy ? task.id : null;
    if (activityChanged) schedulePoll();
    if (!fcitx) {
      nativeBusy = busy;
      $("taskStatus").hidden = !task;
      $("cancel").hidden = !task;
      if (task) $("taskStatus").textContent = nativePhases[task.phase] || task.phase;
      if (revision === statusRevision && taskOwnsStatus && task) {
        setTaskStatus(nativePhases[task.phase] || task.phase,
          task.phase === "succeeded" ? true : ["failed", "cancelled"].includes(task.phase) ? false : undefined);
        if (!busy) taskOwnsStatus = false;
      }
      syncActionButtons();
      $("cancel").disabled = !busy || ((task.kind === "deploy" && task.phase === "deploying") || task.kind === "cleanup");
      if (updateButton) updateButton.disabled = busy || cleanupBusy;
    }
    const fileOutcomes = { succeeded: "最近文件同步：已完成", failed: "最近文件同步：未全部完成，已应用内容已保留",
      running: "最近文件同步：进行中", cancelled: "最近文件同步：已取消，已下载内容已保留", interrupted: "最近文件同步：未正常结束，已应用内容待检查" };
    const lastMerge = (state.applyTasks || []).filter(t => t.kind === "merge" && t.changes?.length).at(-1);
    let text = state.fileSync ? (fileOutcomes[state.fileSync.outcome] || "文件同步：结果待确认") : "文件同步：尚未开始";
    text += merge.length ? "\n词库尚未合并：" + count(merge) + " 个学习快照待合并。"
      : lastMerge?.outcome === "succeeded" ? "\n最近一次词库合并完成。" : "\n没有待合并的学习快照。";
    if (merge.length && lastMerge?.outcome === "failed") text += "上次合并失败，待合并记录已保留。";
    if (deploy.length) text += "\n另有 " + count(deploy) + " 个配置、方案或词典文件更新，需手动部署后生效。";
    else text += "\n没有待部署的配置或词典变更。";
    if (unknown.length) text += "\n另有 " + count(unknown) + " 个未知文件或设备备份缓存，请查看记录并检查用途。";
    $("pendingStatus").textContent = text;
    hasPendingMerge = !!merge.length;
    hasPendingDeploy = !!deploy.length;
    syncActionButtons();
    $("viewPending").disabled = !merge.length && !deploy.length && !unknown.length;
    const signature = JSON.stringify([...merge, ...deploy, ...unknown].map(file => file.id));
    if (signature !== pendingFileSignature) {
      pendingFileSignature = signature;
      $("pendingFiles").replaceChildren();
      const purposes = { "learning-snapshot": "学习词库快照", configuration: "配置", schema: "输入方案", dictionary: "词典", "snapshot-archive": "设备方案/配置备份缓存", unknown: "用途未知" };
      const operations = { added: "新增", modified: "修改", deleted: "删除" };
      const files = new Map();
      for (const file of [...merge, ...deploy, ...unknown]) {
        if (!files.has(file.path)) files.set(file.path, { ...file, operations: new Set() });
        files.get(file.path).operations.add(operations[file.operation] || "变化");
      }
      for (const file of [...files.values()].sort((a, b) => a.path.localeCompare(b.path))) {
        $("pendingFiles").appendChild(contentNode("li", file.path + "（" + (purposes[file.purpose] || "用途待检查") + "，" + [...file.operations].join("、") + "）"));
      }
    }
  } catch (error) { $("pendingStatus").textContent = String(error); }
  finally { pendingStateBusy = false; }
}
$("viewPending").onclick = () => { $("pendingFiles").hidden = !$("pendingFiles").hidden; };
$("deployPending").onclick = () => $("redeploy").onclick();
$("applyAndroidSettings").onclick = async () => {
  if (!window.confirm("将手动应用云端 Android 专属设置并重启应用，继续吗？")) return;
  setStatus("等待输入空闲后应用 Android 设置…");
  try { const result = await invoke("apply_android_settings"); setStatus(result.text, result.ok); }
  catch (error) { setStatus(String(error), false); }
};

$("mergePending").onclick = async () => {
  setTaskStatus("等待输入空闲后继续合并词库…");
  try { await showTaskReply(await invoke("merge_pending_sync")); await pollSyncPending(); }
  catch (error) { setStatus(String(error), false); }
};
async function pollTask() {
  if (document.hidden || !ready || !fcitx || pollPending || updateBusy) return;
  pollPending = true;
  const revision = statusRevision;
  try {
    const result = await invoke("fcitx_status");
    const busy = !["idle", "succeeded", "failed", "cancelled", "interrupted"].includes(result.state);
    if (nativeBusy !== busy) { nativeBusy = busy; schedulePoll(); }
    if (updateButton) updateButton.disabled = busy || cleanupBusy;
    $("taskStatus").textContent = (stages[result.state] || nativePhases[result.state] || result.state) +
      (result.error ? "：" + (errors[result.error] || result.error) : "");
    // Update the task's waiting message, but preserve newer save/probe/update feedback.
    // A poll started before a new request must not complete that newer request.
    if (taskOwnsStatus && revision === statusRevision) {
      setTaskStatus($("taskStatus").textContent,
        result.state === "succeeded" ? true : result.state === "failed" ? false : undefined);
      if (["succeeded", "failed", "cancelled", "interrupted"].includes(result.state)) taskOwnsStatus = false;
    }
    syncActionButtons();
    $("cancel").disabled = !busy || ["changing-device-id", "updating"].includes(result.state);
  } catch (e) {
    ready = false;
    for (const id of ACTIONS) $(id).disabled = true;
    $("cancel").disabled = true;
    setStatus(String(e), false);
  } finally { pollPending = false; }
}
async function init() {
  const info = await invoke("frontend_info");
  fcitx = info.frontend === "fcitx5-rime";
  android = info.frontend === "qiwo-android";
  $("verifyDownload").hidden = !(info.verifyDownloadSupported ?? (info.frontend === "weasel"));
  cleanupSupported = !!info.cleanupSupported;
  syncApplySupported = !!info.syncApplySupported;
  cleanupReason = info.cleanupReason || "请更新并启动齐我输入法本体，以启用清理";
  systemInstalled = !!info.systemInstall;

  if (info.frontend === "qiwo-android") {
    document.querySelector("h1").textContent = "齐我助手";
    $("locations").hidden = false;
    $("locationPaths").textContent = "数据目录：" + info.userDir + "；设置保存在应用内部存储中";
    $("autoSyncMinutes").step = "1";
    $("autoHint").textContent = "0 表示关闭定时同步；开启时至少 15 分钟。由 Android 后台调度，关闭助手仍有效，实际执行时间可能延后；正在输入或维护时等待。";
    $("taskStatus").hidden = $("cancel").hidden = false;
    $("redeploy").textContent = "部署 Rime";
    $("androidSettingsRow").hidden = $("androidSettingsHint").hidden = false;
  }
  const assistantVersion = info.companionVersion || "未知";
  document.querySelector(".sub").textContent = fcitx
    ? "齐我助手 " + assistantVersion + " · Fcitx5 " + (info.packageVersion || info.version)
    : "齐我助手 " + assistantVersion + (info.imeVersion ? " · 输入法 " + info.imeVersion : "") + "；数据目录：" + info.userDir;
  if (fcitx) {
    $("locations").hidden = false;
    $("locationPaths").textContent = "数据目录：" + info.userDir + "；同步配置：" + info.configFile;
    document.querySelector("h1").textContent = "齐我输入法设置";
    $("serverLabel").textContent = "WebDAV 完整同步目录地址";
    $("serverUrl").placeholder = "https://dav.example.com/qiwo-rime-sync";
    for (const id of ["remotePath", "remoteLabel", "push", "pull"]) $(id).hidden = true;
    $("autoSyncMinutes").max = "10080";
    $("autoSyncMinutes").step = "1";
    $("autoHint").textContent = "定时同步由 Fcitx5 后台执行，关闭助手仍有效；0 表示关闭，最多 10080 分钟。保存后约 5 秒内生效，首次等待一个间隔；正在输入、部署或更新时延后，失败后按间隔重试。留空密码可保留已有凭据。";
    $("password").placeholder = "留空保留已保存的密码或环境变量";
    $("save").textContent = "保存配置";
    $("taskStatus").hidden = $("cancel").hidden = false;
  }
  const config = await invoke("load_config");
  for (const f of FIELDS) $(f).value = String(config[f] ?? "");
  savedConfig = { ...config };
  savedFormSnapshot = JSON.stringify(readForm());
  ready = true;
  syncActionButtons();
  if (fcitx) await pollTask();
  if (syncApplySupported) {
    await pollSyncPending();
  } else {
    $("pendingStatus").textContent = "请更新并启动齐我输入法本体，以启用安全同步和待合并、待部署管理。";
    for (const id of ["sync", "redeploy", "mergePending", "deployPending"]) $(id).disabled = true;
  }
  let timer;
  let polling = false;
  const schedule = () => {
    if (timer !== undefined) clearTimeout(timer);
    if (!document.hidden && !polling) timer = setTimeout(tick,
      updateBusy || nativeBusy || activeNativeId || cleanupBusy || taskOwnsStatus ? 600 : 5000);
  };
  async function tick() {
    timer = undefined;
    if (document.hidden || polling) return;
    polling = true;
    try {
      if (updateBusy) { if (fcitx) await pollUpdate(); }
      else { if (fcitx) await pollTask(); await pollSyncPending(); }
    } finally { polling = false; schedule(); }
  }
  document.addEventListener("visibilitychange", () => {
    clearTimeout(timer);
    if (!document.hidden) void tick();
  });
  schedulePoll = schedule;
  schedule();
}
$("cancel").onclick = async () => {
  try {
    if (activeNativeId) await invoke("cancel_native_sync", { id: activeNativeId });
    else if (fcitx) await invoke("fcitx_cancel");
    else return;
    setTaskStatus("已请求取消；正在进行的词典维护结束后会停止，已传输的文件不会回滚");
    if (fcitx) await pollTask();
    await pollSyncPending();
  } catch (e) { setStatus(String(e), false); }
};

async function saveForm() {
  const config = readForm();
  await invoke("save_config", { config });
  if (fcitx) {
    const info = await invoke("frontend_info");
    $("deviceId").value = info.deviceId;
    config.deviceId = info.deviceId;
  }
  savedConfig = config;
  savedFormSnapshot = JSON.stringify(readForm());
  invalidateContent();
}
$("save").onclick = async () => {
  setStatus("正在保存配置…");
  try {
    await saveForm();
    setStatus("配置已保存", true);
  } catch (e) {
    setStatus(String(e), false);
  }
};

$("redeploy").onclick = async () => {
  setTaskStatus("等待输入空闲后手动部署…");
  try {
    const summary = await invoke("redeploy", android ? { force: true } : undefined);
    await showTaskReply(summary);
  } catch (e) {
    setStatus(String(e), false);
  }
};

$("probe").onclick = async () => {
  setStatus("连接测试中…");
  try {
    const summary = await invoke("probe", { config: readForm() });
    setStatus(summary.text, summary.ok);
  } catch (e) {
    setStatus(String(e), false);
  }
};

async function runUpdateCheck() {
  if (updateBusy) return;
  updateButton = null;
  setStatus("正在查询最新版本…");
  const revision = statusRevision;
  try {
    const info = await invoke("check_update");
    if (revision !== statusRevision) return;
    setStatus(info.text, info.ok);
    const el = $("status");
    if (info.companionVersion) {
      // Desktop hosts update the assistant independently of the input method.
      el.appendChild(document.createTextNode("　"));
      const sb = document.createElement("button");
      sb.textContent = "更新助手";
      sb.disabled = nativeBusy || cleanupBusy || contentBusy;
      sb.onclick = async () => {
        if (updateBusy || nativeBusy || cleanupBusy || contentBusy) {
          setStatus("请等待同步、部署或内容任务完成后更新助手。", false);
          return;
        }
        sb.disabled = true;
        updateBusy = true; schedulePoll();
        updateTarget = null;
        for (const id of ACTIONS) $(id).disabled = true;
        $("cancel").disabled = true;
        setStatus("正在下载助手 " + info.companionVersion + (android ? "…请按系统提示确认安装。" : "…完成后会自动重启。"));
        let accepted = false;
        try {
          const r = await invoke("self_update", { version: info.companionVersion });
          accepted = r.ok && !r.awaitingConfirmation;
          setStatus(r.text, r.ok);
        } catch (e) {
          setStatus(String(e), false);
        } finally {
          if (!accepted) {
            updateBusy = false;
            syncActionButtons();
            updateCleanupCount(); updateCleanupApproval();
            await pollSyncPending();
          }
        }
      };
      el.appendChild(sb);
    }
    if (info.canInstall && info.imeVersion) {
      // The selected Linux frontend owns the download and installation flow.
      el.appendChild(document.createTextNode("　"));
      const b = document.createElement("button");
      updateButton = b;
      b.textContent = "更新输入法";
      b.disabled = nativeBusy || cleanupBusy;
      b.onclick = async () => {
        if (updateBusy || nativeBusy || cleanupBusy || contentBusy) {
          setStatus("请等待当前同步、部署或内容操作完成后再更新。", false);
          return;
        }
        if (fcitx && JSON.stringify(readForm()) !== savedFormSnapshot) {
          setStatus("有未保存的配置，请先保存后再更新。", false);
          return;
        }
        b.disabled = true;
        updateBusy = true; schedulePoll();
        updateTarget = info.imeVersion;
        updateStartedAt = Date.now();
        for (const id of ACTIONS) $(id).disabled = true;
        $("cancel").disabled = true;
        $("previewCleanup").disabled = $("executeCleanup").disabled = true;
        let restarting = false;
        let accepted = false;
        setStatus(fcitx ? "正在下载输入法 " + info.imeVersion + "…校验后会备份词库并请求系统授权。"
          : "正在启动输入法更新程序…");
        try {
          const r = await invoke("install_ime_update", { version: info.imeTag || info.imeVersion });
          accepted = r.ok && !r.awaitingConfirmation;
          setStatus(r.text, r.ok);
          if (fcitx) {
            const state = await invoke("fcitx_update_status");
            if (state.restartRequired && state.version === updateTarget && state.startedAt >= updateStartedAt &&
                ["succeeded", "failed"].includes(state.state)) {
              await invoke("restart_fcitx_assistant");
              restarting = true;
              return;
            }
          }
        } catch (e) {
          setStatus(String(e), false);
        } finally {
          if (!restarting) {
            updateBusy = false;
            syncActionButtons();
            b.disabled = accepted && !fcitx;
            updateCleanupCount(); updateCleanupApproval();
            if (fcitx) await pollTask();
          }
        }
      };
      el.appendChild(b);
    } else if (info.url) {
      // win/mac：输入法本体托盘的「检查更新」才是一键路径，这里只兜底给链接。
      el.appendChild(document.createTextNode("　"));
      const a = document.createElement("a");
      a.href = "#";
      a.textContent = "打开下载页";
      a.onclick = (ev) => { ev.preventDefault(); invoke("open_url", { url: info.url }); };
      el.appendChild(a);
    }
  } catch (e) {
    if (revision === statusRevision) setStatus(String(e), false);
  }
}

async function pollUpdate() {
  if (!fcitx || !updateBusy || !updateTarget) return;
  try {
    const result = await invoke("fcitx_update_status");
    if (result.version === updateTarget && result.startedAt >= updateStartedAt &&
        !["succeeded", "failed"].includes(result.state)) setStatus(result.text);
  } catch (_) { /* The install command returns the final error and restoration result. */ }
}

$("checkUpdate").onclick = runUpdateCheck;
$("verifyDownload").onclick = async () => {
  if (updateBusy) return;
  const button = $("verifyDownload");
  button.disabled = true;
  setStatus("正在验证正式助手下载和校验，不会替换现有版本…");
  try { const result = await invoke("verify_update_download"); setStatus(result.text, result.ok); }
  catch (error) { setStatus(String(error), false); }
  finally { button.disabled = false; }
};

for (const [id, mode] of [["sync", "sync"], ["push", "push"], ["pull", "pull"]]) {
  $(id).onclick = async () => {
    setStatus("同步中…");
    try {
      await saveForm();
      const summary = await invoke("run_sync", { mode, config: readForm() });
      await showTaskReply(summary);
    } catch (e) {
      setStatus(String(e), false);
    }
  };
}


let contentInventory = null;
let contentLimit = 100;
let contentRevision = 0;
let cleanupRevision = 0;
let cleanupBusy = false, cleanupPlan = null, activeCleanupId = null;
const cleanupSelection = new Set();
const issueLabels = { untracked: "云端未被清单记录", "missing-remote": "清单记录但云端缺失",
  excluded: "不在当前同步范围", "local-unknown": "本地状态未知" };
const categoryLabels = { config: "配置", phrase: "短语", snapshot: "词库快照", metadata: "同步元数据", other: "其他文件" };
function bytesLabel(value) {
  if (value === null || value === undefined) return "大小未知";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let n = value, i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return (i ? n.toFixed(1) : n) + " " + units[i];
}
function dateLabel(value) { return value ? new Date(value).toLocaleString() : "未知"; }
function contentNode(tag, text, className) {
  const node = document.createElement(tag);
  node.textContent = text;
  if (className) node.className = className;
  return node;
}
function invalidateContent() {
  contentRevision++;
  clearCleanup();
  contentInventory = null;
  $("contentResults").hidden = true;
  $("contentSummary").textContent = "";
  $("contentWarnings").textContent = "";
  $("contentStatus").textContent = "配置已更新，请重新扫描。";
}
function onlyLocal(file) {
  return file.local && !file.remote && contentInventory.remoteComplete;
}
function renderContentFiles() {
  if (!contentInventory) return;
  const search = $("contentSearch").value.trim().toLowerCase();
  const device = $("contentDeviceFilter").value;
  const issue = $("contentIssueFilter").value;
  const files = contentInventory.files.filter(file => (!search || file.path.toLowerCase().includes(search)) &&
    (!device || (device === "shared" ? !file.deviceId : file.deviceId === device.slice(3))) &&
    (!issue || (issue === "attention" ? file.issues.length > 0 : issue === "local-only" ? onlyLocal(file) : file.issues.includes(issue))));
  $("contentFiles").replaceChildren();
  for (const file of files.slice(0, contentLimit)) {
    const card = contentNode("div", "", "inventory-card");
    if (selectableForCleanup(file)) {
      const check = document.createElement("input");
      check.type = "checkbox"; check.className = "cleanup-select";
      check.setAttribute("aria-label", "选择文件 " + file.path);
      check.checked = cleanupSelection.has(file.path);
      check.disabled = cleanupBusy;
      check.onchange = () => {
        if (cleanupBusy) return;
        cleanupPlan = null;
        if (check.checked) cleanupSelection.add(file.path); else cleanupSelection.delete(file.path);
        cleanupRevision++;
        $("cleanupPreview").hidden = true;
        updateCleanupCount();
      };
      card.appendChild(check);
    }
    card.appendChild(contentNode("strong", file.path));
    const local = file.local ? bytesLabel(file.local.size) :
      file.issues.includes("local-unknown") || !contentInventory.localComplete ? "未知" : "不存在";
    const remote = file.remote ? bytesLabel(file.remote.size) : contentInventory.remoteComplete ? "不存在" : "未知";
    card.appendChild(contentNode("div", "本机：" + local + " · 云端：" + remote, "inventory-meta"));
    card.appendChild(contentNode("div", "本机文件时间：" + dateLabel(file.local?.modifiedAt) +
      "；云端文件时间：" + dateLabel(file.remote?.modifiedAt), "inventory-meta"));
    const tracked = file.tracked === null ? "清单状态未知" : file.tracked ? "清单已记录" : "清单未记录";
    for (const label of [categoryLabels[file.category] || "其他文件", tracked,
      ...(file.syncEligible === null ? ["同步范围未知"] : []),
      ...file.issues.map(code => issueLabels[code] || code)]) card.appendChild(contentNode("span", label, "inventory-tag"));
    $("contentFiles").appendChild(card);
  }
  $("contentCount").textContent = files.length ? "显示 " + Math.min(contentLimit, files.length) + " / " + files.length + " 个文件" : "没有符合筛选条件的文件";
  $("contentMore").hidden = files.length <= contentLimit;
}
function renderContent(inventory) {
  clearCleanup();
  contentInventory = inventory;
  contentLimit = 100;
  $("contentResults").hidden = false;
  $("contentWarnings").textContent = inventory.warnings.join("\n");
  const remoteLabel = { ok: "目录可读", missing: "目录尚未创建", unavailable: "无法读取" };
  const manifestLabel = { ok: "已读取", missing: "尚未创建", invalid: "无效或不支持", unavailable: "无法读取" };
  $("contentSummary").textContent = "云端：" + remoteLabel[inventory.remoteStatus] + " · 同步清单：" + manifestLabel[inventory.manifestStatus] +
    "\n" + inventory.devices.length + " 个设备 ID · " + inventory.files.length + " 个文件 · 本机已统计 " + bytesLabel(inventory.localBytes) +
    " · 云端已统计 " + bytesLabel(inventory.remoteBytes) +
    (inventory.unknownRemoteSizes ? "（另有 " + inventory.unknownRemoteSizes + " 个文件大小未知）" : "");
  $("contentDevices").replaceChildren();
  const previous = $("contentDeviceFilter").value;
  $("contentDeviceFilter").replaceChildren();
  for (const [value, label] of [["", "全部设备与公共文件"], ["shared", "公共文件"]]) {
    const option = contentNode("option", label); option.value = value;
    $("contentDeviceFilter").appendChild(option);
  }
  for (const device of inventory.devices) {
    const card = contentNode("div", "", "inventory-card");
    card.appendChild(contentNode("strong", device.id + (device.isCurrent ? " · 本机配置" : " · 状态未知")));
    card.appendChild(contentNode("div", device.fileCount + " 个文件 · 本机 " + bytesLabel(device.localBytes) + " · 云端 " + bytesLabel(device.remoteBytes) +
      (device.unknownRemoteSizes ? "（部分大小未知）" : ""), "inventory-meta"));
    card.appendChild(contentNode("div", "最近文件修改：" + dateLabel(device.latestFileModifiedAt) + "；最近同步：" + dateLabel(device.lastSyncAt), "inventory-meta"));
    if (cleanupSupported && !device.isCurrent) {
      const button = contentNode("button", "预览清理此设备残留", "secondary cleanup-action");
      button.onclick = () => previewCleanup({ kind: "device", deviceId: device.id });
      card.appendChild(button);
    }
    $("contentDevices").appendChild(card);
    const option = contentNode("option", device.id); option.value = "id:" + device.id;
    $("contentDeviceFilter").appendChild(option);
  }
  $("contentDeviceFilter").value = previous === "shared" || inventory.devices.some(d => "id:" + d.id === previous) ? previous : "";
  renderContentFiles();
}
async function inspectContent({ scroll = true } = {}) {
  if (!ready || contentBusy || cleanupBusy || !savedConfig) return;
  contentBusy = true;
  clearCleanup();
  const revision = ++contentRevision;
  $("inspectContent").disabled = true;
  $("inspectContent").textContent = "扫描中…";
  $("contentPanel").hidden = false;
  if (scroll) $("contentPanel").scrollIntoView?.({ behavior: "smooth", block: "start" });
  $("contentResults").hidden = true;
  $("contentSummary").textContent = $("contentWarnings").textContent = "";
  $("contentStatus").textContent = "正在读取云端目录与本机文件信息…";
  try {
    const result = await invoke("inspect_sync_content", { config: { ...savedConfig } });
    if (revision !== contentRevision) return;
    renderContent(result);
    if (!cleanupSupported) $("contentWarnings").textContent += "\n" + cleanupReason;
    $("contentStatus").textContent = (result.localComplete && result.remoteComplete ? "扫描完成" : "扫描结束，结果不完整") +
      " · " + dateLabel(result.scannedAt) + "。同步期间内容可能变化，可刷新核对。";
  } catch (error) {
    if (revision === contentRevision) {
      contentInventory = null;
      $("contentStatus").textContent = "扫描失败：" + String(error);
    }
  } finally {
    contentBusy = false;
    $("inspectContent").disabled = !ready;
    $("inspectContent").textContent = "刷新同步内容";
    updateCleanupCount();
  }
}
$("inspectContent").onclick = () => inspectContent();
for (const id of ["contentSearch", "contentDeviceFilter", "contentIssueFilter"]) {
  $(id).oninput = () => { contentLimit = 100; renderContentFiles(); };
}
$("contentMore").onclick = () => { contentLimit += 100; renderContentFiles(); };
function selectableForCleanup(file) {
  return cleanupSupported && file.deviceId && file.category !== "metadata" && !file.path.split("/").some(part => part.startsWith(".")) &&
    !file.path.startsWith("sync/" + contentInventory.currentDeviceId + "/") &&
    !["installation.yaml", "user.yaml"].includes(file.path);
}
function updateCleanupCount() {
  $("previewCleanup").textContent = "预览清理所选文件（" + cleanupSelection.size + "）";
  $("previewCleanup").disabled = !cleanupSelection.size || cleanupBusy || contentBusy || updateBusy || !ready;
}
function clearCleanup() {
  cleanupRevision++;
  cleanupSelection.clear();
  cleanupPlan = null;
  $("cleanupApproved").checked = $("cleanupPaused").checked = false;
  $("executeCleanup").disabled = true;
  $("cleanupPreview").hidden = true;
  updateCleanupCount();
}
function updateCleanupApproval() {
  $("executeCleanup").disabled = !ready || !cleanupPlan || cleanupBusy || updateBusy || !$("cleanupPaused").checked || !$("cleanupApproved").checked;
}
async function previewCleanup(selection) {
  if (!cleanupSupported || !ready || cleanupBusy || contentBusy || updateBusy || !contentInventory) return;
  cleanupBusy = true; schedulePoll(); cleanupPlan = null;
  const revision = ++cleanupRevision, contentSnapshot = contentRevision;
  $("cleanupApproved").checked = $("cleanupPaused").checked = false;
  updateCleanupCount(); updateCleanupApproval();
  $("cleanupPreview").hidden = false;
  $("cleanupDetails").textContent = "正在读取实际文件并核对清理范围…";
  $("cleanupPaths").replaceChildren();
  $("cleanupPreview").scrollIntoView?.({ behavior: "smooth", block: "start" });
  try {
    const result = await invoke("preview_sync_cleanup", { selection });
    if (revision !== cleanupRevision || contentSnapshot !== contentRevision) return;
    cleanupPlan = result;
    const paths = Object.keys(result.plan.files);
    const directories = result.plan.directories || [];
    const remoteBytes = Object.values(result.plan.files).reduce((n, file) => n + (file.remote?.size || 0), 0);
    $("cleanupDetails").textContent = (selection.kind === "device" ? "拟清理设备残留：" + selection.deviceId : "拟清理所选设备文件") +
      "\n共 " + paths.length + " 个文件、" + directories.length + " 个候选空目录，云端文件 " + bytesLabel(remoteBytes) + "\n本机备份位置：" + result.backupPath +
      "\n预览有效期为 30 分钟，执行时再次核对内容；文件变化会停止清理。只移除确认为空的目录，仍有内容的目录会保留。";
    for (const path of paths) $("cleanupPaths").appendChild(contentNode("li", path));
    for (const path of directories) $("cleanupPaths").appendChild(contentNode("li", path + "/（仅为空时移除）"));
  } catch (error) {
    if (revision === cleanupRevision) $("cleanupDetails").textContent = "无法生成预览：" + String(error);
  } finally { cleanupBusy = false; updateCleanupCount(); updateCleanupApproval(); }
}
$("previewCleanup").onclick = () => previewCleanup({ kind: "files", paths: [...cleanupSelection].sort() });
$("closeCleanupPreview").onclick = () => { if (cleanupBusy) return; clearCleanup(); };
$("cleanupPaused").onchange = $("cleanupApproved").onchange = updateCleanupApproval;
$("executeCleanup").onclick = async () => {
  if (!ready || cleanupBusy || updateBusy || !cleanupPlan || !$("cleanupPaused").checked || !$("cleanupApproved").checked) return;
  const id = cleanupPlan.id, revision = cleanupRevision;
  cleanupBusy = true; schedulePoll(); cleanupPlan = null; activeCleanupId = id;
  updateCleanupCount(); updateCleanupApproval();
  $("cleanupPaused").disabled = $("cleanupApproved").disabled = $("closeCleanupPreview").disabled = true;
  $("cancelCleanup").disabled = false;
  for (const action of ACTIONS) $(action).disabled = true;
  $("cleanupOutcome").textContent = "正在备份到本机并删除所选残留，请保持其他设备暂停同步…";
  $("cleanupOutcome").scrollIntoView?.({ behavior: "smooth", block: "start" });
  try {
    const result = await invoke("execute_sync_cleanup", { id, otherSyncPaused: true });
    if (revision !== cleanupRevision) return;
    $("cleanupOutcome").textContent = (result.complete ? "清理完成：" : "清理未完成：" + (result.message || "请重新扫描确认剩余内容") + "\n") + "云端 " + result.remoteDeleted.length + " 个文件，本机缓存 " + result.localRemoved.length +
      " 个文件；移除空目录：云端 " + (result.remoteDirectoriesDeleted || []).length + " 个、本机 " + (result.localDirectoriesRemoved || []).length +
      " 个。" + (result.backupPath ? "\n本机备份：" + result.backupPath + "\n备份仅保存在本机，不参与同步，也不会自动删除。" : "") + "\n本地学习词库未清空；旧设备再次同步时，文件可能重新出现。" +
      ((result.directoriesKept || []).length ? "\n以下目录仍有内容，已保留：\n" + result.directoriesKept.join("\n") : "");
    $("cleanupPreview").hidden = true;
  } catch (error) {
    if (revision === cleanupRevision) $("cleanupOutcome").textContent = String(error) + "\n请等待任务结束后重新扫描，不要重复执行旧预览。";
  } finally {
    cleanupBusy = false; activeCleanupId = null;
    $("cancelCleanup").disabled = true;
    syncActionButtons();
    $("cleanupPaused").disabled = $("cleanupApproved").disabled = $("closeCleanupPreview").disabled = false;
    $("cleanupPaused").checked = $("cleanupApproved").checked = false;
    updateCleanupCount(); updateCleanupApproval();
    await pollSyncPending();
    // Re-read both sides after success, partial failure or cancellation. Do not
    // keep showing the pre-cleanup inventory or infer deletion from a preview.
    await inspectContent({ scroll: false });
    $("cleanupOutcome").scrollIntoView?.({ behavior: "smooth", block: "start" });
  }
};

$("cancelCleanup").onclick = async () => {
  if (!cleanupBusy || !activeCleanupId) return;
  $("cancelCleanup").disabled = true;
  try {
    const accepted = await invoke("cancel_sync_cleanup", { id: activeCleanupId });
    $("cleanupOutcome").textContent = accepted
      ? "已请求取消，正在等待任务停止。已完成的清理不会回滚；请保留备份并重新扫描。"
      : "任务已结束或尚未开始执行，请稍后核对结果。";
  } catch (error) { $("cleanupOutcome").textContent = String(error); $("cancelCleanup").disabled = false; }
};

const initialized = init();
initialized.catch((e) => setStatus(String(e), false));

// 输入法托盘的「检查更新」是带 --update-ime 拉起助手的，这时直接进更新流程，
// 用户不用再在界面里找一次按钮——那样就不是「一个按钮完成」了。
invoke("startup_action")
  .then(async (action) => {
    try { await initialized; } catch (_) { /* Update failure receipts also work if the daemon could not restart. */ }
    if (action === "update-result") {
      const result = await invoke("fcitx_update_status");
      setStatus(result.text, result.ok);
      return;
    }
    if (!ready) return;
    if (action === "update-ime") runUpdateCheck();
    if (!action && fcitx && systemInstalled) await runUpdateCheck();
  })
  .catch(() => {});
