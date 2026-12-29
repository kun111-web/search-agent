const tabsEl = document.querySelector("#tabs");
const urlInput = document.querySelector("#url");
const backBtn = document.querySelector("#back");
const forwardBtn = document.querySelector("#forward");
const reloadBtn = document.querySelector("#reload");
const secureEl = document.querySelector("#secure");
const progressEl = document.querySelector("#progress");
const collectorBtn = document.querySelector("#toggle-collector");

let editingUrl = false;
let composingUrl = false;
let state = null;
let tabsSignature = "";

function signatureOf(nextState) {
  return nextState.tabs
    .map((tab) => [tab.id, tab.title, tab.favicon].join("\u0000"))
    .concat(nextState.activeTabId || "")
    .join("\u0001");
}

function renderTabs() {
  tabsEl.replaceChildren(
    ...state.tabs.map((tab) => {
      const button = document.createElement("button");
      button.className = `tab${tab.id === state.activeTabId ? " active" : ""}`;
      button.type = "button";
      button.dataset.id = tab.id;

      if (tab.favicon) {
        const icon = document.createElement("img");
        icon.src = tab.favicon;
        icon.alt = "";
        icon.referrerPolicy = "no-referrer";
        button.append(icon);
      } else {
        const dot = document.createElement("i");
        dot.className = "dot";
        button.append(dot);
      }

      const title = document.createElement("span");
      title.textContent = tab.title || "新标签页";
      button.append(title);

      const close = document.createElement("button");
      close.className = "close";
      close.type = "button";
      close.dataset.close = tab.id;
      close.textContent = "×";
      button.append(close);
      return button;
    }),
  );
}

function render(nextState) {
  if (!nextState) {
    return;
  }
  state = nextState;

  // 加载进度、agent 心跳都会推状态过来，但标签条大多数时候没变，不值得整条重建。
  const signature = signatureOf(state);
  if (signature !== tabsSignature) {
    tabsSignature = signature;
    renderTabs();
    tabsEl.querySelector(".active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }

  backBtn.disabled = !state.canGoBack;
  forwardBtn.disabled = !state.canGoForward;
  reloadBtn.title = state.loading ? "停止" : "刷新";
  progressEl.hidden = !state.loading && !state.agentRunning;
  progressEl.classList.toggle("navigating", Boolean(state.loading));
  collectorBtn.textContent = state.agentRunning ? "采集助手 · 运行中" : "采集助手";
  collectorBtn.title = state.collectorOpen ? "收起侧边栏" : "展开侧边栏 (Ctrl+Shift+A)";
  collectorBtn.setAttribute("aria-expanded", String(Boolean(state.collectorOpen)));
  secureEl.className = `secure${state.isSecure ? " ok" : state.displayUrl ? " warn" : ""}`;

  secureEl.title = state.isSecure ? "HTTPS 连接" : state.displayUrl ? "未使用 HTTPS，请勿输入敏感信息" : "新标签页";
  secureEl.setAttribute("aria-label", secureEl.title);
  secureEl.querySelector("path").setAttribute("d", state.isSecure || !state.displayUrl
    ? "M6.5 9V7.2a3.5 3.5 0 0 1 7 0V9M5.5 9h9v7h-9z"
    : "M10 3 2.8 16h14.4L10 3z M10 8v3.5 M10 14v.2");

  if (!editingUrl) {
    urlInput.value = state.displayUrl;
  }
}

tabsEl.addEventListener("click", async (event) => {
  const closeId = event.target.dataset.close;
  if (closeId) {
    event.stopPropagation();
    await window.browser.closeTab(closeId);
    return;
  }

  const tab = event.target.closest(".tab");
  if (tab?.dataset.id) {
    await window.browser.activateTab(tab.dataset.id);
  }
});

document.querySelector("#new-tab").addEventListener("click", () => window.browser.createTab());
document.querySelector("#back").addEventListener("click", () => window.browser.goBack());
document.querySelector("#forward").addEventListener("click", () => window.browser.goForward());
document.querySelector("#reload").addEventListener("click", () => window.browser.reload());
document.querySelector("#home").addEventListener("click", () => window.browser.goHome());
document.querySelector("#collect").addEventListener("click", () => window.browser.collect());
document.querySelector("#files").addEventListener("click", () => window.browser.showFilesMenu());
const releaseButton = document.querySelector("#new-release");
window.browser.onUpdate(({ available, latest }) => {
  releaseButton.hidden = !available;
  releaseButton.title = `发现 v${latest}，已验证，重启后安装`;
});
releaseButton.onclick = () => window.browser.installUpdate();

const fileNotice = document.querySelector("#file-notice");
let noticeTimer;
window.browser.onFileEvent((event) => {
  clearTimeout(noticeTimer);
  fileNotice.hidden = false;
  fileNotice.dataset.state = event.state;
  document.querySelector("#file-message").textContent = event.message;
  if (event.state === "completed") noticeTimer = setTimeout(() => { fileNotice.hidden = true; }, 8000);
});
document.querySelector("#dismiss-file-notice").addEventListener("click", () => { fileNotice.hidden = true; });
collectorBtn.addEventListener("click", () => window.browser.toggleCollector());

urlInput.addEventListener("compositionstart", () => { composingUrl = true; });
urlInput.addEventListener("compositionend", () => { composingUrl = false; });
document.querySelector("#omnibox").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (composingUrl) return;
  const destination = urlInput.value;
  editingUrl = false;
  urlInput.blur();
  await window.browser.navigate(destination);
});

urlInput.addEventListener("focus", () => {
  editingUrl = true;
  urlInput.select();
});

urlInput.addEventListener("blur", () => {
  composingUrl = false;
  editingUrl = false;
  if (state) {
    urlInput.value = state.displayUrl;
  }
});

window.addEventListener("keydown", (event) => {
  if (event.isComposing || composingUrl) return;
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "l") {
    event.preventDefault();
    urlInput.focus();
    urlInput.select();
  }
});

window.browser.onState(render);
window.browser.ready().then(render);

tabsEl.addEventListener("wheel", (event) => { tabsEl.scrollLeft += event.deltaY || event.deltaX; }, { passive: true });
