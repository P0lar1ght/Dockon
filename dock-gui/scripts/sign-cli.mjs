// 给 Release 上终端版的安装包签名：把每个 dock-<target>.tar.gz.sha256 用自动升级那把 minisign 钥匙签好
// （绑定版本号），传成 ….sha256.sig。dock 0.4.2 起 `dock upgrade` 和后台自动升级装之前都验它
// （dock-surfaces/dock-cli/src/setup/signature.rs），没签好的新版装不上——所以 release 工作流一跑完就签。
//
//   node scripts/sign-cli.mjs            # 签 tauri.conf.json 里那个版本
//   node scripts/sign-cli.mjs v0.4.2     # 指定 tag
//
// `npm run bundle -- --upload` 传完 App 之后也会调它。私钥：TAURI_SIGNING_PRIVATE_KEY，
// 或 DOCK_UPDATER_KEY 指的文件，或 ~/.tauri/dock-updater.key（只在维护者本机）。

import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "P0lar1ght/Dockon";
const gui = resolve(dirname(fileURLToPath(import.meta.url)), "..");

/** 签 `tag` 上所有终端版安装包的 sha256 并传上去；没有私钥、Release 上还没有包时报错。 */
export function signCliRelease(tag) {
  const version = tag.replace(/^v/, "");
  const work = mkdtempSync(join(tmpdir(), "dock-sign-"));
  try {
    const keyFile = privateKeyFile(work);
    execFileSync("gh", ["release", "download", tag, "--repo", REPO, "-p", "dock-*.tar.gz.sha256", "-D", work], {
      stdio: "inherit",
    });
    const sums = readdirSync(work).filter((n) => n.endsWith(".tar.gz.sha256"));
    if (!sums.length) throw new Error(`${tag} 上没有终端版的安装包（release 工作流跑完了吗？）`);
    for (const name of sums) {
      execFileSync(
        "npx",
        ["tauri", "signer", "sign", "-f", keyFile, "-p", process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ?? "", "--app-version", version, join(work, name)],
        { cwd: gui, stdio: ["ignore", "ignore", "inherit"] },
      );
    }
    const sigs = sums.map((n) => join(work, `${n}.sig`));
    execFileSync("gh", ["release", "upload", tag, ...sigs, "--clobber", "--repo", REPO], { stdio: "inherit" });
    console.log(`终端版签名：${sums.length} 个安装包（${tag}）`);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

/** 本机有没有签名私钥（没有就签不了，要到有私钥的机器上补签）。 */
export function hasSigningKey() {
  return Boolean(process.env.TAURI_SIGNING_PRIVATE_KEY) || existsSync(process.env.DOCK_UPDATER_KEY ?? join(homedir(), ".tauri", "dock-updater.key"));
}

function privateKeyFile(work) {
  if (process.env.TAURI_SIGNING_PRIVATE_KEY) {
    const file = join(work, "key");
    writeFileSync(file, process.env.TAURI_SIGNING_PRIVATE_KEY, { mode: 0o600 });
    return file;
  }
  const keyPath = process.env.DOCK_UPDATER_KEY ?? join(homedir(), ".tauri", "dock-updater.key");
  if (!existsSync(keyPath)) throw new Error(`没找到签名私钥 ${keyPath}`);
  return keyPath;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const version = JSON.parse(readFileSync(join(gui, "src-tauri", "tauri.conf.json"), "utf8")).version;
  signCliRelease(process.argv[2] ?? `v${version}`);
}
