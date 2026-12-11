// The same assistant UI uses a bounded asynchronous Android transport.
(() => {
  if (!window.QiwoAndroid) return;
  let sequence = 0;
  const pending = new Map();
  window.__QIWO_ASSISTANT__ = {
    invoke(command, args = {}) {
      if (pending.size >= 32) return Promise.reject("助手请求过多，请稍候");
      const id = String(++sequence);
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => { pending.delete(id); reject("助手请求超时，请查看任务状态"); }, 10 * 60 * 1000);
        pending.set(id, { resolve, reject, timer });
        try { window.QiwoAndroid.postMessage(JSON.stringify({ id, command, args })); }
        catch (_) { clearTimeout(timer); pending.delete(id); reject("无法连接 Android 助手服务"); }
      });
    },
    complete(response) {
      const call = pending.get(response.id);
      if (!call) return;
      clearTimeout(call.timer);
      pending.delete(response.id);
      if (response.ok) call.resolve(response.value);
      else call.reject(response.error || "助手操作失败");
    }
  };
})();
