(function refreshControlMain() {
  const LABEL = /^(刷新|重新加载|更新|点击刷新|加载更多|加载更多内容|查看更多|显示更多|refresh|reload|load more|show more|new (posts|items|messages|tweets))$/i;
  const COUNTER = /\d+\s*条(新|最新|更新)/;
  const candidates = document.querySelectorAll(
    "button,a[role='button'],[role='button'],[class*='refresh'],[class*='Refresh'],[class*='more'],[class*='More'],[class*='new-'],[id*='refresh']",
  );

  for (const element of candidates) {
    const text = (element.innerText || element.textContent || "").replace(/\s+/g, " ").trim();
    if (!text || text.length > 20) {
      continue;
    }
    if (!LABEL.test(text) && !COUNTER.test(text)) {
      continue;
    }
    if (element.getClientRects().length === 0) {
      continue;
    }
    if (element.tagName === "A" && element.getAttribute("href") && !/^#|^javascript:/i.test(element.getAttribute("href"))) {
      continue;
    }
    element.click();
    return text;
  }
  return "";
})()
