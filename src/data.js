// This file is embedded after collector.js in the local panel. Never insert HTML
// from a document, model response or migration report into this privileged page.
const el = (id) => document.getElementById(id);
const dates = (stamp) => {
  if (!stamp) return "暂无";
  const date = new Date(stamp);
  return Number.isNaN(+date) ? String(stamp) : date.toLocaleString("zh-CN", { hour12: false });
};
const diskSize = (n) => {
  const part = Math.max(0, Number(n) || 0);
  const unit = Math.min(4, Math.floor(Math.log2(Math.max(1, part)) / 10));
  return (part / (1024 ** unit)).toFixed(unit ? 2 : 0) + " " + ["B","KiB","MiB","GiB","TiB"][unit];
};
const labels = { fresh: "全新资料", completed: "兼容检查完成", partial: "有待处理项目", failed: "检查失败", pending: "尚未检查" };
function describe(report) {
  const warnings = Array.isArray(report.warnings) ? report.warnings.map(String) : [];
  const info = [
    "兼容检查结果　" + (labels[report.status] || "未知"),
    "检查时间　" + dates(report.checkedAt),
    "有效归档 " + report.archiveCount + " 篇，原始池 " + report.poolCount + " 条。",
    "跳过无效记录 " + (report.skipped || 0) + " 条。",
    report.strategy, "原件位置　" + report.originalDir,
    report.backupId ? "备份编号　" + report.backupId : "",
    "备份目录　" + report.backupDir,
    ...(warnings.length ? ["", "请检查下列项目", ...warnings, "原件已保留。请先备份，再检查文件或在设置中重新填写不可用的密钥。"] : []),
    report.legacy ? "网站登录资料独立保存，可能需要重新登录。" : ""
  ];
  info.push("", "归档日数　" + report.days + " 天",
    "JSONL " + report.jsonlDays + " 天，JSON " + report.jsonDays + " 天。",
    "同日以 JSONL 为准的旧文件 " + report.shadowedJson + " 份，已迁移标记 " + report.migratedFiles + " 份。",
    "业务文件 " + report.files + " 份，共 " + diskSize(report.bytes) + "。",
    "报告文件　" + report.reportPath);
  return info.filter((s) => s !== undefined).join("\n");
}

function dataHint(message, error = false) {
  el("data-hint").dataset.error = String(error);
  el("data-hint").textContent = message;
}
let refreshingData = 0;
let dataBusy = false;
async function refreshData() {
  const sequence = ++refreshingData;
  const data = await window.browser.dataStatus();
  if (sequence !== refreshingData) return;
  el("version").textContent = "v" + data.version;
  const rows = [
    ["数据目录", data.dataDir], ["历史归档", data.archiveCount.toLocaleString("zh-CN") + " 篇"],
    ["业务数据占用", diskSize(data.dataBytes)], ["最近备份", dates(data.lastBackupAt)],
    ["迁移状态", labels[data.migration.status] || "未知"], ["备份目录", data.backupDir]
  ];
  el("data-info").replaceChildren(...rows.flatMap(([key, value]) => [
    Object.assign(document.createElement("dt"), { textContent: key }),
    Object.assign(document.createElement("dd"), { textContent: value })
  ]));
  const select = el("backup-id");
  const previous = select.value;
  select.replaceChildren(...data.backups.map((v) => new Option(
    dates(v.createdAt) + " · " + v.archiveCount + " 篇 · " + diskSize(v.bytes) + " · " + v.id.slice(-6), v.id
  )));
  if (!select.options.length) select.add(new Option("暂无备份", ""));
  if (data.backups.some((b) => b.id === previous)) select.value = previous;
  select.disabled = !select.value;
  el("restore").disabled = dataBusy || !select.value;
}

// Subscribe before the native handshake. Preferences may arrive before or
// after the first window is ready. Both must be ready for the single check.
const updateStartup = new Promise(resolve => window.browser.onUpdateStartup(resolve));
function setupUpdates(enabled) {
  const auto = el("auto-update");
  const check = el("check-update");
  const status = el("update-status");
  const install = el("install-update");
  auto.checked = enabled;
  auto.disabled = false;
  let startupPending = enabled;
  async function run() {
    startupPending = false;
    if (check.disabled) return;
    check.disabled = true;
    status.textContent = "正在检查更新，发现新版后将自动下载并校验…";
    try {
      const { available, latest } = await window.browser.checkUpdate();
      status.dataset.available = String(available);
      status.textContent = available ? `发现新版 v${latest}，已下载并通过验证。` : "已是最新版本。";
      install.hidden = !available;
    } catch (error) {
      status.dataset.available = "false";
      status.textContent = error.message || "检查更新失败，请稍后重试。";
      install.hidden = true;
    } finally {
      check.disabled = false;
    }
  }
  install.onclick = () => window.browser.installUpdate();
  check.onclick = run;
  auto.onchange = async () => {
    startupPending = false;
    auto.disabled = true;
    try {
      // A preference change must not submit unsaved credentials or site edits.
      await window.browser.saveSettings({ autoCheckUpdates: auto.checked });
    } catch (error) {
      auto.checked = !auto.checked;
      status.textContent = error.message || "无法保存更新偏好。";
    } finally {
      auto.disabled = false;
    }
  };
  updateStartup.then(() => {
    if (startupPending) return run();
  });
}

async function backupAction(restore) {
  if (dataBusy) return;
  dataBusy = true;
  el("restore").disabled = true;
  el("backup").disabled = true;
  dataHint(restore ? "正在核对备份并等待确认…" : "正在备份并校验文件…");
  try {
    if (restore) {
      const result = await window.browser.restore(el("backup-id").value);
      dataHint(result.cancelled ? "已取消恢复。" : "已恢复。应用即将重新启动。");
    } else {
      const result = await window.browser.backup();
      await refreshData();
      el("backup-id").value = result.id;
      dataHint("备份已校验 · " + result.archiveCount + " 篇归档 · " + diskSize(result.bytes));
    }
  } catch (error) {
    dataHint(error.message, true);
  } finally {
    dataBusy = false;
    el("backup").disabled = false;
    el("restore").disabled = !el("backup-id").value;
  }
}

async function showReport() {
  const report = await window.browser.migrationReport();
  el("report-text").textContent = describe(report);
  el("report-text").hidden = false;
  el("report").textContent = "收起报告";
  el("report-text").scrollIntoView({ block: "nearest" });
}
el("report").onclick = () => {
  if (el("report-text").hidden) return showReport();
  el("report-text").hidden = true;
  el("report").textContent = "查看迁移报告";
};
el("open-data").onclick = () => window.browser.openData();
el("open-backups").onclick = () => window.browser.openBackups();
el("backup").onclick = () => backupAction(false);
el("restore").onclick = () => backupAction(true);
el("refresh-data").onclick = refreshData;
el("dismiss-migration").onclick = async () => {
  await window.browser.acknowledge();
  el("migration").hidden = true;
};
el("see-report").onclick = () => {
  showTab("settings");
  el("data-section").open = true;
  void showReport();
};
window.browser.onMigration((report) => {
  if (!report.legacy) return;
  el("migration-title").textContent = "已发现旧版 Search Agent 数据";
  el("migration-summary").textContent = [
    "已保留数据库和个人设置，兼容检查识别出 " + report.archiveCount + " 篇归档、" + report.poolCount + " 条原始记录。",
    report.status === "partial" ? "有项目需要处理。跳过无效记录 " + (report.skipped || 0) + " 条，详情见迁移报告。" : "",
    ...(report.warnings || []).slice(0, 3),
    "网站可能需要重新登录。"
  ].filter(Boolean).join("\n");
  el("migration").hidden = false;
});

window.browser.onCollect((page) => {
  showTab("task");
  const section = el("snapshot");
  section.hidden = false;
  section.open = true;
  el("snapshot-title").textContent = page.title || page.url;
  el("snapshot-meta").textContent = [page.url, page.language, page.textLength + " 字符", dates(page.collectedAt)].filter(Boolean).join(" · ");
  el("snapshot-body").textContent = page.excerpt || "没有可提取的正文。";
  const links = Array.isArray(page.links) ? page.links : [];
  el("snapshot-count").textContent = "网页链接 · " + links.length;
  el("snapshot-links").replaceChildren(...links.map(({ text, href }) =>
    Object.assign(document.createElement("li"), { textContent: (text ? text + "　" : "") + href })
  ));
  const button = el("copy-snapshot");
  button.textContent = page.textLength > page.excerpt.length ? "复制完整正文" : "复制正文";
  button.disabled = !page.text;
  button.onclick = async () => {
    await window.browser.copyText(page.text);
    button.textContent = "已复制";
  };
  section.scrollIntoView({ block: "nearest" });
});

function keyState(settings) {
  const fallback = settings.hasFallbackKey && settings.fallbackBaseUrl && settings.fallbackModel;
  el("fallback-state").textContent = fallback ? "备用模型已启用 · " + settings.fallbackModel : "备用模型、采集与导入";
  el("key-warning").textContent = settings.keyWarning || "";
  el("key-warning").hidden = !settings.keyWarning;
  for (const [name, tick, row, saved] of [
    ["api-key", "clear-key", "clear-key-row", settings.hasKey],
    ["fallback-api-key", "clear-fallback", "clear-fallback-row", settings.hasFallbackKey]
  ]) {
    const field = el(name);
    const checkbox = el(tick);
    field.value = "";
    field.disabled = false;
    field.placeholder = saved ? "已保存 · 留空保留" : "粘贴 API Key";
    checkbox.checked = false;
    checkbox.onchange = () => { field.disabled = checkbox.checked; if (checkbox.checked) field.value = ""; };
    el(row).hidden = !saved && !settings.keyWarning;
  }
}
function showSites(settings) {
  for (const i of [1, 2]) {
    const site = (settings.defaultSites || [])[i - 1];
    el("site-" + i).value = site?.url || "";
    el("label-" + i).value = site?.label || "";
  }
}
async function saveForm() {
  settingsHint.dataset.error = "false";
  let settings;
  try {
    settings = await window.browser.saveSettings(readSettingsForm());
  } catch (error) {
    settingsHint.dataset.error = "true";
    settingsHint.textContent = error.message || "保存失败，请检查设置。";
    return false;
  }
  if (settings.cancelled) { settingsHint.textContent = "已取消保存。"; return false; }
  keyState(settings);
  showSites(settings);
  defaultSites = settings.defaultSites || [];
  return true;
}

el("import-legacy-api").hidden = !window.browser.canImportLegacy;
for (const [id, source] of [["import-api", "file"], ["import-legacy-api", "legacy"]]) {
  el(id).onclick = async () => {
    const hint = el("import-hint");
    const panel = el("panel-settings");
    panel.inert = true;
    hint.dataset.error = "false";
    hint.textContent = "正在读取 API 配置…";
    try {
      const settings = await window.browser.importApi(source);
      if (settings.cancelled) {
        hint.textContent = "已取消导入，设置未变。";
        return;
      }
      showApiSettings(settings);
      hint.textContent = "已导入并保存 API 配置。" + (settings.importWarning || "请核对接口地址，再按需测试连接。");
      settingsHint.textContent = "尚未测试新配置。测试连接将保存表单并调用已配置的模型，可能产生费用。";
    } catch (error) {
      hint.dataset.error = "true";
      hint.textContent = error.message || "导入失败。";
    } finally {
      panel.inert = false;
    }
  };
}
