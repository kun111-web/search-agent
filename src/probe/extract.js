(function extractPageMain(linkLimit) {
  const readText = (node) => (node && node.innerText ? node.innerText.trim() : "");
  const noisy = /nav|header|footer|sidebar|comment|recommend|related|share|advert|menu|toolbar|login/i;
  const selectors = [
    "article",
    "[itemprop='articleBody']",
    ".article-content",
    ".article__content",
    ".article-body",
    ".post-content",
    ".Post-RichText",
    ".rich_media_content",
    "#js_content",
    ".entry-content",
    ".content-article",
    ".syl-article-base",
    "main",
    "[role='main']",
  ];

  let text = "";
  for (const selector of selectors) {
    for (const node of document.querySelectorAll(selector)) {
      if (noisy.test(`${node.className} ${node.id}`)) {
        continue;
      }
      const candidate = readText(node);
      if (candidate.length > text.length) {
        text = candidate;
      }
    }
    if (text.length > 400) {
      break;
    }
  }

  if (text.length < 200) {
    const joined = Array.from(document.querySelectorAll("p"))
      .map((node) => readText(node))
      .filter((item) => item.length > 40)
      .join("\n");
    if (joined.length > text.length) {
      text = joined;
    }
  }

  if (text.length < 80) {
    text = document.body ? document.body.innerText : "";
  }

  const links = [];
  const seen = new Set();
  for (const anchor of document.querySelectorAll("a[href]")) {
    const href = anchor.href;
    if (!/^https?:/i.test(href) || seen.has(href)) {
      continue;
    }
    seen.add(href);
    links.push({ text: (anchor.innerText || "").trim().slice(0, 80), href });
    if (links.length >= linkLimit) {
      break;
    }
  }

  return {
    text: text.slice(0, 1200000),
    links,
    metaDescription: document.querySelector('meta[name="description"]')?.content?.slice(0, 1000) || "",
    language: document.documentElement.lang || "",
  };
})(20)
