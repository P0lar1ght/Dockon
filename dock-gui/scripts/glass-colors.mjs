// 玻璃材质下手写浅色底的换色表（Vite 插件，虚拟模块 `virtual:glass-colors.css`）。
//
// 组件里写着大量不透的浅色底：bg-white、bg-[#f5f5f7]、hover:bg-hover、bg-[#fef2f2]……落在玻璃上是一块块补丁。
// 这里扫 src/ 里真用到的这些类，换成半透的；新写的色值下次构建（开发时改完文件）自动带上，不用登记。
// （深色主题的换法见 dark-colors.mjs，两张表各管各的：这张生效时压过那张。）
//
// 规则：
// - 白（卡片、按钮）→ 半透白 --glass-white；灰 → 一层烟灰，越深的灰越浓；
//   浅彩底（提示、徽标、差异行）→ 同色相的半透，原来越浓的越浓。
// - 深色块、彩色实底（按钮、标记点）、已经半透的彩色不动。
// - 只管玻璃面上的（SCOPE）。浮着的（absolute / fixed）自己有底，不换；
//   `.glass-keep` 和它里面的是「纸」（网页画面、PDF、表格、开关圆钮），不换。
//
// 生成的规则不进 @layer、只有一个类那么具体：压得过 Tailwind，压不过 styles.css 里玻璃自己的类。

import fs from "node:fs";
import path from "node:path";
import { VARIANTS, alphaOf, escapeClass, parseHex, toOklch } from "./dark-colors.mjs";

const VIRTUAL_ID = "virtual:glass-colors.css";
const RESOLVED_ID = "\0" + VIRTUAL_ID;

const SCOPE =
  ':where([data-material="glass"]) :where(.glass-pane, .glass-sidebar, .glass-bar, .glass-popover, .glass-dialog, .glass-card, .glass-note)';
const SKIP = ":not(:where(.absolute, .fixed, .glass-keep, .glass-keep *, .sw-flow *))";

/** 主题变量的底色（styles.css 的 @theme）。 */
const NAMED = {
  white: "#ffffff",
  window: "#f5f5f7",
  sidebar: "#f7f7f8",
  pane: "#fafafa",
  fill: "#f0f0f2",
  selected: "#e8e8ec",
  hover: "#ededf0",
  line: "#e8e8ec",
  "line-soft": "#ececf0",
  "line-strong": "#e5e5ea",
};

const CLASS_RE = new RegExp(
  String.raw`(?<![\w\-:\[])((?:[a-z][a-z-]*:)*)(bg|border|border-t|border-b|border-l|border-r)-(\[#[0-9a-fA-F]{3,8}\]|${Object.keys(NAMED).join("|")})(?:\/(\d{1,3}|\[0?\.\d+\]))?(?![\w\-\[])`,
  "g",
);

const pct = (n) => `${Math.round(n * 10) / 10}%`;
const smoke = (n) => `oklch(var(--gs) / ${pct(n)})`;

/** 中性灰：浅色里的亮度 → 烟灰的浓淡（%）。窗口底 #f5f5f7、填充 #f0f0f2、选中 #e8e8ec、按下 #d1d1d6。 */
const SMOKE = ["#d1d1d6", "#e5e5ea", "#e8e8ec", "#f0f0f2", "#f5f5f7"].map((hex, i) => [toOklch(parseHex(hex)).L, [15, 10, 9, 6.5, 4][i]]);
function smokeFor(L) {
  if (L <= SMOKE[0][0]) return SMOKE[0][1];
  for (let i = 1; i < SMOKE.length; i++) {
    const [x0, y0] = SMOKE[i - 1];
    const [x1, y1] = SMOKE[i];
    if (L <= x1) return y0 + ((L - x0) / (x1 - x0)) * (y1 - y0);
  }
  return SMOKE[SMOKE.length - 1][1];
}

/** 一个浅色底换成什么；不用换就回 `null`。`state`：悬停、按下这类，要比底下那一层看得出来。 */
export function glassFill(hex, state = false) {
  const { a, ...rgb } = parseHex(hex);
  const { L, C, H } = toOklch(rgb);
  if (a < 0.5 || L < 0.85) return null;
  if (C < 0.008) {
    if (L > 0.999 || (!state && L > 0.982)) return "var(--glass-white)";
    return smoke(state ? Math.max(9, smokeFor(L) + 1) : smokeFor(L));
  }
  // 太浓的是实色（浅绿按钮、标记），不是提示底。
  if (C > 0.13) return null;
  const n = Math.min(42, Math.max(8, C * 560)) + (state ? 4 : 0);
  return `oklch(0.7 0.17 ${Math.round((H + 360) % 360)} / calc(${pct(n)} * var(--glass-hue)))`;
}

/** 浅灰的线：不透的 #e8e8ec 在玻璃上是一道亮痕，换成半透的深色细线。彩色的边不动。 */
export function glassLine(hex) {
  const { a, ...rgb } = parseHex(hex);
  const { L, C } = toOklch(rgb);
  if (a < 0.5 || L < 0.83 || L > 0.999 || C >= 0.008) return null;
  return smoke(Math.min(18, Math.max(8, (1.02 - L) * 130)));
}

const SIDE = { t: "-top", b: "-bottom", l: "-left", r: "-right" };

/** 扫 `dir` 下的 .ts / .tsx，生成换色 CSS。`warn` 收认不出的变体。 */
export function buildGlassCss(dir, warn = () => {}) {
  const found = new Map();
  const walk = (d) => {
    for (const entry of fs.readdirSync(d, { withFileTypes: true })) {
      const p = path.join(d, entry.name);
      if (entry.isDirectory()) walk(p);
      else if (/\.(tsx?|jsx?)$/.test(entry.name)) {
        for (const m of fs.readFileSync(p, "utf8").matchAll(CLASS_RE)) found.set(m[0], m);
      }
    }
  };
  walk(dir);

  const base = [];
  const states = [];
  for (const [cls, m] of [...found.entries()].sort((x, y) => x[0].localeCompare(y[0]))) {
    const [, variantStr, utility, raw, opacity] = m;
    const variants = variantStr.split(":").filter(Boolean);
    const specs = variants.map((v) => VARIANTS[v]);
    if (specs.some((v) => !v || v.pseudo || v.selection)) {
      warn(`glass-colors：认不出变体，${cls} 在玻璃上不换色`);
      continue;
    }
    let hex = NAMED[raw] ?? raw.slice(1, -1);
    if (opacity) {
      const { r, g, b } = parseHex(hex);
      hex = `#${[r, g, b, Math.round(alphaOf(opacity) * 255)].map((n) => n.toString(16).padStart(2, "0")).join("")}`;
    }
    const state = specs.some((v) => v.state);
    // bg-line* 是拿底色画的细线、滑轨，按线换。
    const value = utility === "bg" && !raw.startsWith("line") ? glassFill(hex, state) : glassLine(hex);
    if (!value) continue;
    const prop = utility === "bg" ? "background-color" : `border${SIDE[utility.split("-")[1]] ?? ""}-color`;
    const prefix = specs.map((v) => v.prefix ?? "").join("");
    const suffix = specs.map((v) => v.suffix ?? "").join("");
    const rule = `${SCOPE} ${prefix}.${escapeClass(cls)}${suffix}${SKIP} { ${prop}: ${value}; }`;
    (variants.length ? states : base).push(rule);
  }
  return ["/* 生成的（scripts/glass-colors.mjs）：玻璃材质下手写浅色底的换法。别手改。 */", ...base, ...states, ""].join("\n");
}

/** Vite 插件：`import "virtual:glass-colors.css"`；开发时改了组件，换色表跟着重算。 */
export function glassColors({ src = "src" } = {}) {
  let dir = "";
  let css = "";
  const warned = new Set();
  const warn = (msg) => {
    if (warned.has(msg)) return;
    warned.add(msg);
    console.warn(msg);
  };
  return {
    name: "dock-glass-colors",
    configResolved(config) {
      dir = path.resolve(config.root, src);
    },
    resolveId(id) {
      return id === VIRTUAL_ID ? RESOLVED_ID : null;
    },
    load(id) {
      if (id !== RESOLVED_ID) return null;
      css = buildGlassCss(dir, warn);
      return css;
    },
    handleHotUpdate({ file, server }) {
      if (!/\.(tsx?|jsx?)$/.test(file) || !file.startsWith(dir)) return;
      const next = buildGlassCss(dir, warn);
      if (next === css) return;
      const mod = server.moduleGraph.getModuleById(RESOLVED_ID);
      if (mod) {
        server.moduleGraph.invalidateModule(mod);
        server.reloadModule(mod);
      }
    },
  };
}
