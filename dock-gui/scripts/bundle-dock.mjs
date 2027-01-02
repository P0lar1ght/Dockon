#!/usr/bin/env node
// 打包桌面 App，把 dock 一起装进去：拖进「应用程序」就能用，不用另装 dock。
//
//   npm run bundle            # release：cargo build --release -p dock-cli，再 tauri build
//   npm run bundle -- --debug # 快速自测：用 debug 版 dock，tauri build --debug
//
// dock 放进 src-tauri/binaries/dock-cli-<目标三元组>（Tauri sidecar 的命名要求），
// tauri.bundle.conf.json 的 externalBin 把它装到 Dock.app/Contents/MacOS/dock-cli。
// 不叫 dock：macOS 默认不分大小写，会和主程序 Dock 撞成同一个文件。
// 图标 icons/Dock.icon 经 actool 编成 Assets.car 一起放进去（要 Xcode 26+），白天 / 夜间自动换。
// 打了 dmg 的话往里补 scripts/dmg/ 下的文件（去掉隔离标记的脚本 + 安装说明）：还没签名，
// 用户第一次打开会被 Gatekeeper 拦。Tauri 打 dmg 不能加文件，所以转成可写镜像补进去再压回去。
// 自动升级（src-tauri/src/updater.rs）：release 打包顺带出签过名的 Dock_<架构>.app.tar.gz 和 latest.json，
// 放在 bundle/updater/。私钥默认读 ~/.tauri/dock-updater.key（DOCK_UPDATER_KEY 换路径，或直接给
// TAURI_SIGNING_PRIVATE_KEY）；没有私钥就不出更新包，只打 App / dmg。
//   npm run bundle -- --upload  # 打完把 dmg、更新包、latest.json 传到 v<版本> 那个 Release（gh，覆盖同名），
//                               # 再给终端版的安装包签名（scripts/sign-cli.mjs）
// 其余参数原样交给 tauri build（如 --bundles app、--target）。

import { execFileSync } from "node:child_process";
import { copyFileSync, chmodSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { releaseNotes } from "./release-notes.mjs";
import { hasSigningKey, signCliRelease } from "./sign-cli.mjs";

const gui = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repo = resolve(gui, "..");
const upload = process.argv.includes("--upload");
const args = process.argv.slice(2).filter((a) => a !== "--upload");
const debug = args.includes("--debug");
const REPO = "P0lar1ght/Dockon";
const targetIdx = args.indexOf("--target");
const target =
  targetIdx >= 0
    ? args[targetIdx + 1]
    : /host: (\S+)/.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))[1];

const run = (cmd, argv, cwd, env = process.env) => {
  console.log(`$ ${cmd} ${argv.join(" ")}`);
  execFileSync(cmd, argv, { cwd, stdio: "inherit", env });
};

const cargoArgs = ["build", "-p", "dock-cli"];
if (!debug) cargoArgs.push("--release");
if (targetIdx >= 0) cargoArgs.push("--target", target);
run("cargo", cargoArgs, repo);

const targetDir = process.env.CARGO_TARGET_DIR ? resolve(process.env.CARGO_TARGET_DIR) : join(repo, "target");
const built = join(targetDir, ...(targetIdx >= 0 ? [target] : []), debug ? "debug" : "release", "dock");
const sidecar = join(gui, "src-tauri", "binaries", `dock-cli-${target}`);
mkdirSync(dirname(sidecar), { recursive: true });
copyFileSync(built, sidecar);
chmodSync(sidecar, 0o755);
console.log(`内置 dock：${built} → ${sidecar}`);

// 图标：icons/Dock.icon（Icon Composer 格式，浅色 / 深色两套）编成 Assets.car，
// tauri.bundle.conf.json 放进 Resources，Info.plist 的 CFBundleIconName 指向它。
const icons = join(gui, "src-tauri", "binaries", "icon-build");
mkdirSync(icons, { recursive: true });
run(
  "xcrun",
  [
    "actool",
    join(gui, "src-tauri", "icons", "Dock.icon"),
    "--compile",
    icons,
    "--platform",
    "macosx",
    "--minimum-deployment-target",
    "11.0",
    "--app-icon",
    "Dock",
    "--output-partial-info-plist",
    join(icons, "partial.plist"),
  ],
  gui,
);
copyFileSync(join(icons, "Assets.car"), join(gui, "src-tauri", "binaries", "Assets.car"));

// ---- 自动升级的签名 ----
// debug 自测包不出更新包；release 没私钥也只打 App / dmg（说一声）。
const buildEnv = { ...process.env };
const version = JSON.parse(readFileSync(join(gui, "src-tauri", "tauri.conf.json"), "utf8")).version;
const tag = `v${version}`;
// 预发布（带 `-`）不出更新包：latest.json 一传上去，装了正式版的 App 就会被升成 rc。
const prerelease = version.includes("-");
if (prerelease && !debug) console.log(`${tag} 是预发布：不出自动升级的包和 latest.json。`);
let updater = !debug && !prerelease;
if (updater && !buildEnv.TAURI_SIGNING_PRIVATE_KEY) {
  const keyPath = process.env.DOCK_UPDATER_KEY ?? join(homedir(), ".tauri", "dock-updater.key");
  if (existsSync(keyPath)) {
    buildEnv.TAURI_SIGNING_PRIVATE_KEY = readFileSync(keyPath, "utf8").trim();
    buildEnv.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ??= "";
  } else {
    console.warn(`没找到更新签名私钥 ${keyPath}：这次不出自动升级的包（装了的 App 收不到这一版）。`);
    updater = false;
  }
}
const bundleDir = join(gui, "src-tauri", "target", ...(targetIdx >= 0 ? [target] : []), debug ? "debug" : "release", "bundle");
// 上一次打的 dmg 会一直留在 bundle/dmg：这次没打 dmg（--bundles app）或打失败时，下面的补文件、上传会拿到旧版本的包。
rmSync(join(bundleDir, "dmg"), { recursive: true, force: true });
const tauriArgs = ["tauri", "build", "--config", "src-tauri/tauri.bundle.conf.json"];
if (!updater) tauriArgs.push("--config", JSON.stringify({ bundle: { createUpdaterArtifacts: false } }));
run("npx", [...tauriArgs, ...args], gui, buildEnv);

const updaterFiles = updater ? writeUpdaterManifest() : [];

// ---- dmg 补文件 ----
const dmgDir = join(bundleDir, "dmg");
const extras = join(gui, "scripts", "dmg");
if (existsSync(dmgDir)) {
  for (const name of readdirSync(dmgDir).filter((n) => n.endsWith(".dmg"))) addToDmg(join(dmgDir, name), extras);
}

// ---- 上传 ----
// 只认这一版的 dmg（Dock_<版本>_<架构>.dmg）。
const dmgs = existsSync(dmgDir)
  ? readdirSync(dmgDir).filter((n) => n.endsWith(".dmg") && n.includes(`_${version}_`)).map((n) => join(dmgDir, n))
  : [];
// latest.json 最后传：它一出现，装了的 App 就会去下它指的包，包得先在。
const [manifest, ...packages] = updaterFiles;
const first = [...dmgs, ...packages];
if (upload) {
  if (first.length) run("gh", ["release", "upload", tag, ...first, "--clobber", "--repo", REPO], gui);
  if (manifest) run("gh", ["release", "upload", tag, manifest, "--clobber", "--repo", REPO], gui);
  // 终端版的安装包也签上（dock 0.4.2 起装之前验签，预发布也一样）。按有没有私钥判断，不看 latest.json：
  // 预发布不出 latest.json，但它的终端版照样要签。
  if (debug) {
    // 自测包不上传终端版签名。
  } else if (hasSigningKey()) {
    signCliRelease(tag);
  } else {
    console.warn(`没有签名私钥：终端版安装包没签，0.4.2 起的 dock 装不上 ${tag}。到有私钥的机器上跑 node scripts/sign-cli.mjs ${tag}。`);
  }
} else if (first.length) {
  console.log(`\n传到 Release（先包后 latest.json）：`);
  console.log(`  gh release upload ${tag} ${first.join(" ")} --clobber --repo ${REPO}`);
  if (manifest) console.log(`  gh release upload ${tag} ${manifest} --clobber --repo ${REPO}`);
  console.log(`  node scripts/sign-cli.mjs ${tag}   # 给终端版安装包签名`);
  console.log(`或重跑时加 --upload。`);
}

/**
 * 自动升级的清单：把 bundle/macos 里签好名的 Dock.app.tar.gz 改名成 Dock_<架构>.app.tar.gz，
 * 和 latest.json 一起放进 bundle/updater/。回 [latest.json, 包, 签名]。
 * latest.json 传到 Release 上，App 从 releases/latest/download/latest.json 取（tauri.conf.json 的 plugins.updater）。
 */
function writeUpdaterManifest() {
  const macos = join(bundleDir, "macos");
  const tarball = existsSync(macos) && readdirSync(macos).find((n) => n.endsWith(".app.tar.gz"));
  if (!tarball || !existsSync(join(macos, `${tarball}.sig`))) {
    throw new Error(`${macos} 里没有签过名的 .app.tar.gz（createUpdaterArtifacts 没生效？）`);
  }
  const arch = target.startsWith("aarch64") ? "aarch64" : target.startsWith("x86_64") ? "x86_64" : null;
  if (!arch || !target.includes("apple-darwin")) throw new Error(`自动升级的清单只支持 macOS：${target}`);
  const out = join(bundleDir, "updater");
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  const name = `Dock_${arch}.app.tar.gz`;
  copyFileSync(join(macos, tarball), join(out, name));
  copyFileSync(join(macos, `${tarball}.sig`), join(out, `${name}.sig`));
  const manifest = {
    version,
    // App 的「重启更新」和空闲弹窗里显示；完整的说明 App 里链到 Release 页。
    notes: releaseNotes(readFileSync(join(gui, "..", "CHANGELOG.md"), "utf8"), version) ?? "",
    pub_date: new Date().toISOString(),
    platforms: {
      [`darwin-${arch}`]: {
        signature: readFileSync(join(out, `${name}.sig`), "utf8").trim(),
        url: `https://github.com/${REPO}/releases/download/${tag}/${name}`,
      },
    },
  };
  const manifestPath = join(out, "latest.json");
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`自动升级：${out}（${name} + latest.json，${tag}）`);
  return [manifestPath, join(out, name), join(out, `${name}.sig`)];
}

function addToDmg(dmg, dir) {
  const rw = `${dmg}.rw.dmg`;
  const mount = `${dmg}.mnt`;
  rmSync(rw, { force: true });
  run("hdiutil", ["convert", dmg, "-format", "UDRW", "-o", rw], gui);
  run("hdiutil", ["attach", rw, "-nobrowse", "-noautoopen", "-mountpoint", mount], gui);
  try {
    for (const name of readdirSync(dir)) run("cp", ["-p", join(dir, name), join(mount, name)], gui);
  } finally {
    run("hdiutil", ["detach", mount], gui);
  }
  rmSync(dmg);
  run("hdiutil", ["convert", rw, "-format", "UDZO", "-imagekey", "zlib-level=9", "-o", dmg], gui);
  rmSync(rw);
  console.log(`dmg 里补了：${readdirSync(dir).join("、")}`);
}
