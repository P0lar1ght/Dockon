// App 里「这版改了什么」：从 CHANGELOG.md 里那一版的一节提炼成几行，写进 latest.json 的 notes。
// 整节动辄上万字，App 只放得下要点：每条新增取粗体标题（没有粗体就取第一句），
// 最多 MAX 条，其余和修复、变更只报个数；完整的看 Release 页（App 里有链接）。

const MAX = 6;

/** 一条要点的标题：`**标题**：…` 取标题；没有粗体取到第一个标点为止。 */
function headline(bullet) {
  const text = bullet.replace(/^- /, "").trim();
  const bold = text.match(/^\*\*(.+?)\*\*/);
  const raw = bold ? bold[1] : text.split(/[：。；;]/)[0];
  const plain = raw.replace(/\[([^\]]+)\]\([^)]*\)/g, "$1").replace(/\*\*/g, "").trim();
  return plain.length > 40 ? `${plain.slice(0, 39)}…` : plain;
}

/**
 * CHANGELOG 里 `## [version]` 那一节 → 几行纯文字；找不到这一节回 null。
 * @param {string} changelog
 * @param {string} version 不带 v
 */
export function releaseNotes(changelog, version) {
  const lines = changelog.split("\n");
  const start = lines.findIndex((l) => l.startsWith(`## [${version}]`));
  if (start < 0) return null;
  const sections = new Map();
  let current = null;
  for (const line of lines.slice(start + 1)) {
    if (line.startsWith("## ")) break;
    if (line.startsWith("### ")) {
      current = line.slice(4).trim();
      sections.set(current, []);
    } else if (current && line.startsWith("- ")) {
      sections.get(current).push(line);
    }
  }
  const out = [];
  const added = sections.get("新增") ?? [];
  for (const b of added.slice(0, MAX)) out.push(`· ${headline(b)}`);
  if (added.length > MAX) out.push(`· 另有 ${added.length - MAX} 项新功能`);
  const counts = [...sections]
    .filter(([name, items]) => name !== "新增" && items.length > 0)
    .map(([name, items]) => `${name} ${items.length} 处`);
  if (counts.length) out.push(counts.join(" · "));
  return out.length ? out.join("\n") : null;
}
