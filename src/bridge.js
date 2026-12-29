// Compiled into local panels. Remote controllers disable WebMessage and host objects.
((role) => {
  // Only the three embedded, navigation-locked panels have a transport.
  const webview = window.chrome?.webview;
  const webkit = window.webkit?.messageHandlers?.workbench;
  const host = webview || {
    postMessage: (request) => webkit.postMessage(JSON.stringify(request)),
    addEventListener: (_, receive) => Object.defineProperty(window, "__receiveNative", {
      value: (data) => receive({ data })
    })
  };
  const listeners = new Map();
  const pending = new Map();
  let serial = 0;
  const invoke = (channel, ...args) => new Promise((resolve, reject) => {
    if (pending.size >= 256) return reject(new Error("请求过多，请稍后重试"));
    const id = ++serial;
    // Native file selection and confirmation can remain open at the user's discretion.
    const timeout = ["settings:import", "updates:install"].includes(channel) ? null : setTimeout(() => {
      pending.delete(id);
      reject(new Error("操作超时，请检查运行状态后重试"));
    }, 180000);
    pending.set(id, { resolve, reject, timeout });
    host.postMessage({ id, channel, args });
  });
  const subscribe = (channel) => (callback) => {
    if (!listeners.has(channel)) listeners.set(channel, new Set());
    const group = listeners.get(channel);
    group.add(callback);
    return () => group.delete(callback);
  };
  host.addEventListener("message", ({ data }) => {
    if (role === "collector" && data.channel === "agent:events") {
      for (const event of data.payload) {
        for (const cb of listeners.get("agent:event") || []) cb(event);
      }
      return;
    }
    if (data.channel) {
      for (const cb of listeners.get(data.channel) || []) cb(data.payload);
      return;
    }
    const task = pending.get(data.id);
    if (!task) return;
    clearTimeout(task.timeout);
    pending.delete(data.id);
    if (data.error) task.reject(new Error(data.error));
    else task.resolve(data.result);
  });
  const methods = (names) => Object.fromEntries(Object.entries(names).map(
    ([name, channel]) => [name, (...args) => invoke(channel, ...args)]
  ));
  if (role === "orb") {
    window.orb = Object.freeze({
      ...methods({
        restore: "orb:restore", setExpanded: "orb:expanded", dragStart: "orb:drag-start",
        dragEnd: "orb:drag-end", resizeStart: "orb:resize-start", resizeEnd: "orb:resize-end",
        markRead: "orb:mark-read", copyText: "orb:copy-text", setInteractive: "orb:interactive",
        stepFont: "orb:font-step"
      }),
      onCards: subscribe("orb:cards"), onStatus: subscribe("orb:status"),
      onFont: subscribe("orb:font"), onLayout: subscribe("orb:layout")
    });
    return;
  }
  const toolbar = {
    showFilesMenu: "files:menu", createTab: "tabs:create", closeTab: "tabs:close",
    activateTab: "tabs:activate", navigate: "tabs:navigate", goBack: "nav:back",
    goForward: "nav:forward", reload: "nav:reload", goHome: "nav:home",
    zoomIn: "nav:zoom-in", zoomOut: "nav:zoom-out", resetZoom: "nav:zoom-reset",
    collect: "page:collect", toggleCollector: "collector:toggle"
  };
  const collector = {
    closeCollector: "collector:close", getDefaultSites: "sites:default", getSettings: "settings:get",
    importApi: "settings:import", checkUpdate: "updates:check",
    saveSettings: "settings:save", testSettings: "settings:test", getCacheStats: "cache:stats",
    clearCache: "cache:clear", getArchiveDays: "archive:days", getArchiveDay: "archive:day",
    removeArchiveDay: "archive:remove-day", removeArchiveItem: "archive:remove-item",
    clearArchive: "archive:clear", exportArchive: "archive:export", getAgentState: "agent:state",
    minimizeToOrb: "orb:minimize", startCollect: "collect:start", stopCollect: "collect:stop",
    startFilter: "filter:start", stopFilter: "filter:stop", copyText: "result:copy",
    dataStatus: "data:status", openData: "data:open", openBackups: "data:backups",
    backup: "data:backup", restore: "data:restore", migrationReport: "data:report",
    acknowledge: "data:ack"
  };
  window.browser = Object.freeze({
    canImportLegacy: role === "collector" && Boolean(webview),
    onUpdateStartup: subscribe("updates:startup"),
    ...methods(role === "chrome" ? toolbar : collector), ready: () => invoke("browser:ready"),
    installUpdate: () => invoke("updates:install"), onUpdate: subscribe("updates:result"),
    onState: subscribe("browser:state"), onCollect: subscribe("page:collected"),
    onFileEvent: subscribe("files:event"), onAgent: subscribe("agent:event"),
    onMigration: subscribe("data:migration")
  });
  window.addEventListener("unhandledrejection", (event) => {
    const issue = document.getElementById("app-issue") || document.createElement("button");
    issue.id = "app-issue";
    issue.title = "点击关闭";
    issue.textContent = event.reason?.message || "操作没有完成，请稍后重试";
    issue.onclick = () => issue.remove();
    document.body.append(issue);
    event.preventDefault();
  });
})("__PANEL__");
