// 玻璃材质的换色表（scripts/glass-colors.mjs）：手写的浅色底都要换成半透的，实色不动。
import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { buildGlassCss, glassFill, glassLine } from "../scripts/glass-colors.mjs";

const css: string = buildGlassCss(fileURLToPath(new URL("../src", import.meta.url)));

test("白 → 半透白，灰 → 烟灰，越深越浓", () => {
  assert.equal(glassFill("#ffffff"), "var(--glass-white)");
  assert.equal(glassFill("#fafafa"), "var(--glass-white)");
  const n = (hex: string) => Number(/ ([\d.]+)%/.exec(glassFill(hex) ?? "")?.[1]);
  assert.ok(n("#f5f5f7") < n("#f0f0f2") && n("#f0f0f2") < n("#e8e8ec") && n("#e8e8ec") < n("#d1d1d6"));
});

test("浅彩底留着色相；按钮、标记点、深色块不动", () => {
  assert.match(glassFill("#fef2f2") ?? "", /^oklch\(0\.7 0\.17 1\d /);
  assert.match(glassFill("#eaf3ff") ?? "", /^oklch\(0\.7 0\.17 2[45]\d /);
  for (const solid of ["#0a84ff", "#34c759", "#1c1c1e", "#8e8e93", "#0a84ff14"]) assert.equal(glassFill(solid), null);
});

test("悬停比底下那一层看得出来；纯白的线不换", () => {
  assert.notEqual(glassFill("#f7f7f8", true), glassFill("#f7f7f8"));
  assert.equal(glassLine("#ffffff"), null);
  assert.ok(glassLine("#e8e8ec"));
});

// 以前是手写的清单，漏了 16 种颜色，在玻璃上是一块块不透的补丁。
test("以前漏掉的颜色都在表里", () => {
  for (const hex of ["#fff7e6", "#fff4e5", "#e8f5ec", "#fff4e0", "#f7f7f9", "#fffaf0", "#eef3ff", "#fdf8e1", "#f0f4fa", "#effaf1"]) {
    assert.ok(css.includes(`.bg-\\[\\#${hex.slice(1)}\\]`), hex);
  }
  assert.ok(css.includes(".hover\\:bg-hover:hover"));
});

test("浮着的、标了 glass-keep 的不换", () => {
  for (const rule of css.split("\n").filter((l) => l.includes("{"))) assert.match(rule, /:not\(:where\([^)]*\.fixed[^)]*\.glass-keep/);
});
