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

/** GitHub 给 `## [0.4.2] - 2027-01-02` 生成的锚点：`042---2027-01-02`。 */
function anchor(heading) {
  return heading
    .replace(/^#+\s*/, "")
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s-]/gu, "")
    .replace(/\s/g, "-");
}

/** CHANGELOG 里 `## [name]` 那一节的原文（不含标题），和标题本身；找不到回 null。 */
export function changelogSection(changelog, name) {
  const lines = changelog.split("\n");
  const start = lines.findIndex((l) => l.startsWith(`## [${name}]`));
  if (start < 0) return null;
  const rest = lines.slice(start + 1);
  const end = rest.findIndex((l) => l.startsWith("## "));
  const body = (end < 0 ? rest : rest.slice(0, end)).join("\n").trim();
  return body ? { heading: lines[start], body } : null;
}

/** 发布说明里认自己写过没有的标记：重跑发版命令不叠两份。 */
export const RELEASE_MARK = (tag) => `<!-- dock-release:${tag} -->`;

const DESKTOP_APP = (version) => `## 桌面 App

**\`Dock_${version}_aarch64.dmg\`**（Apple 芯片 Mac）：打开后把 Dock 拖进「应用程序」。App 自带 \`dock\`，不用另装。已经装着 0.4.1 以后版本的会自己升级，不用下载。

还没做苹果签名 / 公证，第一次打开 macOS 可能说「已损坏」或「无法验证开发者」。dmg 里有 \`修复无法打开.command\`（双击；被拦就右键 →「打开」）和 \`安装说明.txt\`，或者在终端执行：

\`\`\`sh
xattr -dr com.apple.quarantine /Applications/Dock.app
\`\`\`

\`Dock_aarch64.app.tar.gz\` 和 \`latest.json\` 是给自动升级用的，不用手动下。命令行 \`dock\` 用 \`install.sh\` 或 \`dock upgrade\`。`;

/**
 * 整份发布说明：CHANGELOG 这一版的原文 + 桌面 App 的安装说明 + GitHub 自动生成的 PR 列表（`generated`）。
 * 已经写过（带标记）回 null，调用方就不再改。预发布用 `[Unreleased]` 那一节。
 * @returns {string | null} 要写的新说明；null = 不用改
 */
export function releaseBody(changelog, version, generated, repo = "P0lar1ght/Dockon") {
  const tag = `v${version}`;
  if (generated.includes(RELEASE_MARK(tag))) return null;
  const prerelease = version.includes("-");
  const section = changelogSection(changelog, prerelease ? "Unreleased" : version);
  const parts = [RELEASE_MARK(tag)];
  if (section) {
    parts.push(section.body);
    if (!prerelease) {
      parts.push(`完整的历史见 [CHANGELOG](https://github.com/${repo}/blob/${tag}/CHANGELOG.md#${anchor(section.heading)})。`);
    }
  }
  parts.push(DESKTOP_APP(version));
  if (generated.trim()) parts.push(generated.trim());
  return `${parts.join("\n\n")}\n`;
}
