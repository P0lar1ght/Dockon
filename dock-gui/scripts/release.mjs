#!/usr/bin/env node
// 一条命令发版（在维护者本机跑：签名私钥只在这里）。
//
//   cd dock-gui && npm run release            # 发 tauri.conf.json 里那个版本
//   cd dock-gui && npm run release -- --yes   # 打 tag 前不再问
//   cd dock-gui && npm run release -- --rebuild   # Release 上已经有 App 也重打、重传
//
// 按顺序做完，哪一步失败就停在哪（修好重跑，做过的步骤会跳过）：
//   1. 版本号三处一致（根 Cargo.toml、dock-gui/package.json、tauri.conf.json）；正式版要有 CHANGELOG 那一节。
//   2. tag 还没推：确认当前就是最新的 origin/main、没有没提交的改动，问一句后打 tag 并推送。
//   3. 等 release 工作流跑完（出终端版三个平台的包；网络断了接着等）。
//   4. 打桌面 App、传 dmg / 更新包 / latest.json、给终端版签名（scripts/bundle-dock.mjs --upload）。
//      dmg 那步要让 Finder 摆图标：在自己的终端里跑，别在没有「自动化」权限的进程里跑。
//   5. 写发布说明：CHANGELOG 这一版的原文 + 桌面 App 安装说明 + GitHub 生成的 PR 列表（写过就不再写）。
//   6. 核对：正式版的 releases/latest 和 latest.json 指的就是这一版，终端版的签名都在。

import { execFileSync, spawnSync } from "node:child_process";
import { readFileSync, writeFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { createInterface } from "node:readline/promises";
import { fileURLToPath } from "node:url";
import { releaseBody } from "./release-notes.mjs";

const REPO = "P0lar1ght/Dockon";
const TARGETS = ["aarch64-apple-darwin", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"];
const gui = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repo = resolve(gui, "..");
const yes = process.argv.includes("--yes");
const rebuild = process.argv.includes("--rebuild");

const out = (cmd, args, opts = {}) => execFileSync(cmd, args, { cwd: repo, encoding: "utf8", ...opts }).trim();
const step = (n, text) => console.log(`\n== ${n}/6 ${text}`);
const fail = (text) => {
  console.error(`\n发版停在这一步：${text}`);
  process.exit(1);
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const version = JSON.parse(readFileSync(join(gui, "src-tauri", "tauri.conf.json"), "utf8")).version;
const tag = `v${version}`;
const prerelease = version.includes("-");
const changelog = readFileSync(join(repo, "CHANGELOG.md"), "utf8");

// ---- 1. 版本号 ----
step(1, `检查 ${tag}`);
const cargoVersion = /\[workspace\.package\][^[]*?\nversion = "([^"]+)"/.exec(readFileSync(join(repo, "Cargo.toml"), "utf8"))?.[1];
const pkgVersion = JSON.parse(readFileSync(join(gui, "package.json"), "utf8")).version;
if (cargoVersion !== version || pkgVersion !== version) {
  fail(`版本号对不上：Cargo.toml ${cargoVersion}、package.json ${pkgVersion}、tauri.conf.json ${version}`);
}
if (!prerelease && !changelog.includes(`## [${version}]`)) fail(`CHANGELOG.md 里没有 ## [${version}] 这一节`);
console.log(`版本 ${version}${prerelease ? "（预发布）" : ""}`);

// ---- 2. tag ----
step(2, "tag");
const remoteTag = out("git", ["ls-remote", "--tags", "origin", `refs/tags/${tag}`]);
if (remoteTag) {
  console.log(`${tag} 已经推过了，跳过`);
} else {
  out("git", ["fetch", "-q", "origin", "main"]);
  const head = out("git", ["rev-parse", "HEAD"]);
  const main = out("git", ["rev-parse", "origin/main"]);
  if (head !== main) fail(`当前不是最新的 origin/main（HEAD ${head.slice(0, 8)}，origin/main ${main.slice(0, 8)}）：先切到 main 并拉到最新`);
  const dirty = out("git", ["status", "--porcelain", "--untracked-files=no"]);
  if (dirty) fail(`有没提交的改动：\n${dirty}`);
  if (!yes) {
    const rl = createInterface({ input: process.stdin, output: process.stdout });
    const answer = await rl.question(`在 ${head.slice(0, 8)} 上打 ${tag} 并推送？这会触发 release 工作流，发出去就收不回来 [y/N] `);
    rl.close();
    if (answer.trim().toLowerCase() !== "y") fail("没打 tag");
  }
  out("git", ["tag", "-a", tag, "-m", tag, head]);
  out("git", ["push", "-q", "origin", tag]);
  console.log(`已推送 ${tag}`);
}

// ---- 3. 等 release 工作流 ----
step(3, "等 release 工作流（终端版三个平台，大约半小时）");
const gh = (args) => out("gh", [...args, "--repo", REPO]);
let runId = null;
for (let i = 0; !runId; i++) {
  try {
    const runs = JSON.parse(gh(["run", "list", "--workflow", "release.yml", "-L", "20", "--json", "databaseId,headBranch,createdAt"]));
    runId = runs.find((r) => r.headBranch === tag)?.databaseId ?? null;
  } catch {
    // 网络抖了：下一轮再问。
  }
  if (!runId) {
    if (i > 20) fail(`等了 10 分钟也没看到 ${tag} 的 release 工作流`);
    await sleep(30_000);
  }
}
let last = "";
for (;;) {
  let run;
  try {
    run = JSON.parse(gh(["run", "view", String(runId), "--json", "status,conclusion,jobs"]));
  } catch {
    await sleep(30_000);
    continue;
  }
  if (run.status === "completed") {
    if (run.conclusion !== "success") fail(`release 工作流没成功（${run.conclusion}）：gh run view ${runId} --repo ${REPO} --log-failed`);
    console.log("工作流跑完了");
    break;
  }
  const done = run.jobs.filter((j) => j.status === "completed").length;
  const now = `${done}/${run.jobs.length} 个任务完成`;
  if (now !== last) console.log(`  ${now}`);
  last = now;
  await sleep(30_000);
}
const assets = () => JSON.parse(gh(["release", "view", tag, "--json", "assets"])).assets.map((a) => a.name);
const missing = TARGETS.map((t) => `dock-${t}.tar.gz`).filter((n) => !assets().includes(n));
if (missing.length) fail(`Release 上缺终端版的包：${missing.join("、")}`);

// ---- 4. 桌面 App + 终端版签名 ----
step(4, "打桌面 App、上传、给终端版签名");
/** Release 上这一版的 App 和终端版签名是不是都齐了（重跑时跳过打包）。 */
const uploaded = (names) =>
  names.some((n) => n.endsWith(".dmg") && n.includes(`_${version}_`)) &&
  (prerelease || names.includes("latest.json")) &&
  TARGETS.every((t) => names.includes(`dock-${t}.tar.gz.sha256.sig`));
if (!rebuild && uploaded(assets())) {
  console.log("Release 上已经有这一版的 App 和签名，跳过（--rebuild 重打）");
} else {
  const bundle = spawnSync("node", [join(gui, "scripts", "bundle-dock.mjs"), "--upload"], { cwd: gui, stdio: "inherit" });
  if (bundle.status !== 0) fail("打包 / 上传失败（dmg 报 -1743 是没有控制 Finder 的权限：在自己的终端里跑）");
}

// ---- 5. 发布说明 ----
step(5, "发布说明");
const body = releaseBody(changelog, version, JSON.parse(gh(["release", "view", tag, "--json", "body"])).body ?? "", REPO);
if (body) {
  const dir = mkdtempSync(join(tmpdir(), "dock-release-"));
  const file = join(dir, "notes.md");
  writeFileSync(file, body);
  gh(["release", "edit", tag, "--notes-file", file]);
  rmSync(dir, { recursive: true, force: true });
  console.log("已写好");
} else {
  console.log("已经写过，跳过");
}

// ---- 6. 核对 ----
step(6, "核对");
const names = assets();
const problems = [];
for (const t of TARGETS) {
  if (!names.includes(`dock-${t}.tar.gz.sha256.sig`)) problems.push(`终端版 ${t} 没签名`);
}
if (!names.some((n) => n.endsWith(".dmg") && n.includes(`_${version}_`))) problems.push("没有这一版的 dmg");
if (!prerelease) {
  // gh api 不认 --repo：仓库写在路径里。
  const latest = JSON.parse(out("gh", ["api", `repos/${REPO}/releases/latest`])).tag_name;
  if (latest !== tag) problems.push(`releases/latest 是 ${latest}，不是 ${tag}`);
  try {
    const res = await fetch(`https://github.com/${REPO}/releases/latest/download/latest.json`);
    const manifest = await res.json();
    if (manifest.version !== version) problems.push(`latest.json 是 ${manifest.version}`);
  } catch (e) {
    problems.push(`取不到 latest.json：${e.message}`);
  }
}
if (problems.length) fail(problems.join("；"));
console.log(`\n${tag} 发好了：https://github.com/${REPO}/releases/tag/${tag}`);
