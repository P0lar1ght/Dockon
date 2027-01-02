import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { releaseNotes } from "../scripts/release-notes.mjs";

const changelog = `# Changelog

## [Unreleased]

- 还没发的

## [0.4.2] - 2027-01-03

### 新增

- **回滚**：出问题能换回上一版。
  - 缩进的细节不算一条。
- \`dock doctor\` 显示自动升级的状态，出了问题自己能看。
- **[链接](https://example.com)里的字**：只留字。

### 修复

- 一处修复。
- 另一处。

### 变更

- 一处变更。

## [0.4.1] - 2027-01-02

### 新增

- **上一版的**：不该混进来。
`;

test("只提炼这一版：新增取标题，修复和变更报个数", () => {
  assert.equal(
    releaseNotes(changelog, "0.4.2"),
    ["· 回滚", "· `dock doctor` 显示自动升级的状态，出了问题自己能看", "· 链接里的字", "修复 2 处 · 变更 1 处"].join("\n"),
  );
  assert.equal(releaseNotes(changelog, "0.4.1"), "· 上一版的");
  assert.equal(releaseNotes(changelog, "9.9.9"), null);
});

test("真的 CHANGELOG：几行就够，放得进弹窗", () => {
  const real = readFileSync(new URL("../../CHANGELOG.md", import.meta.url), "utf8");
  const notes = releaseNotes(real, "0.4.1");
  assert.ok(notes);
  const lines = notes.split("\n");
  assert.ok(lines.length <= 8, notes);
  assert.equal(lines[0], "· 自动升级");
  assert.match(lines.at(-1)!, /^修复 \d+ 处/);
  assert.ok(lines.every((l) => l.length <= 45), notes);
});

test("发布说明：这一版的原文 + 桌面 App + 自动生成的列表，重跑不叠", async () => {
  const { releaseBody, RELEASE_MARK } = await import("../scripts/release-notes.mjs");
  const generated = "## What's Changed\n* feat: x by @someone";
  const body = releaseBody(changelog, "0.4.2", generated)!;
  assert.ok(body.startsWith(RELEASE_MARK("v0.4.2")));
  assert.ok(body.includes("- **回滚**：出问题能换回上一版。\n  - 缩进的细节不算一条。"), body);
  assert.ok(!body.includes("上一版的"), "别混进别的版本");
  assert.ok(body.includes("CHANGELOG.md#042---2027-01-03"), body);
  assert.ok(body.includes("Dock_0.4.2_aarch64.dmg"));
  assert.ok(body.trimEnd().endsWith(generated));
  assert.equal(releaseBody(changelog, "0.4.2", body), null);
  // 预发布用 [Unreleased]。
  const rc = releaseBody(changelog, "0.5.0-rc.1", "")!;
  assert.ok(rc.includes("还没发的") && !rc.includes("CHANGELOG.md#"), rc);
});
