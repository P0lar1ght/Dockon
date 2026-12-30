// 插件目录里的源码：按绝对路径走 fs/read、fs/write。不绑会话。
// 受信连接能读、改进程自己打得开的文件。配对来的网页不行。
// .dock 在 gitignore 里，fs/list 列不出来，所以按已知文件名直接读；Dock App 的网页文件问 `app/files`。

import { parseAppFiles } from "dock-core";
import { dock } from "../../dock/client";
import { canEditFiles, isConflict, saveFileAt, type SavedFile } from "../../dock/fsEdit";

export interface PluginFile {
  /** 相对插件目录（`app/main.js`）。 */
  name: string;
  /** 绝对路径。 */
  path: string;
  text: string;
  modifiedMs?: number;
  truncated: boolean;
  binary: boolean;
  /** 图片：能放进 `<img src>` 的 data: 地址。 */
  image?: string;
  /** 只知道有这个文件，还没读：网页文件可能很多、很大，点开才读（`readPluginFile`）。 */
  unread?: boolean;
}

/** 一颗插件的目录；`running` = 在跑的就是这一份。 */
export interface PluginDir {
  id: string;
  path: string;
  running: boolean;
}

export interface PluginWorkspace {
  files: PluginFile[];
  /** Dock App 的网页目录（`app/`）；不是 App 就是 `null`。 */
  appDir: string | null;
  /** `appDir` 里的文件列全了没有：没在跑的插件只认得出入口网页。 */
  appListed: boolean;
}

interface FileView {
  path: string;
  size: number;
  modifiedMs?: number;
  kind: "text" | "image" | "binary";
  text?: string;
  truncated?: boolean;
  /** 图片才有。 */
  mime?: string;
  data?: string;
}

const KNOWN = ["source.rhai", "plugin.toml", "panel.html", "README.md"];

function joinAbs(dir: string, name: string): string {
  return `${dir.replace(/[\\/]+$/, "")}/${name}`;
}

async function readOne(path: string): Promise<FileView | null> {
  try {
    return await dock.call<FileView>("fs/read", { path });
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (msg.includes("没有这个路径") || msg.includes("不是文件") || msg.includes("No such file")) return null;
    throw e;
  }
}

function webNames(source: string): string[] {
  const out: string[] = [];
  for (const m of source.matchAll(/web:\s*"([^"]+)"/g)) {
    const name = m[1];
    if (!name || name.includes("..") || name.startsWith("/") || name.includes("\\")) continue;
    if (!out.includes(name)) out.push(name);
  }
  return out;
}

/** 脚本登记的入口网页（`host.register_app` 的 `page`，默认 `app/index.html`）；没登记 App 是 `null`。 */
export function appPage(source: string): string | null {
  const at = source.indexOf("host.register_app(");
  if (at < 0) return null;
  const page = /\bpage:\s*"([^"]+)"/.exec(source.slice(at))?.[1] ?? "";
  return page.includes("/") && !page.startsWith("/") && !page.includes("..") ? page : "app/index.html";
}

/** Dock App 的网页文件。在跑的问 Dock 要整份清单；没在跑（或 Dock 不认得）只有入口那一个。 */
async function appFiles(plugin: PluginDir, page: string): Promise<{ files: PluginFile[]; listed: boolean }> {
  const dir = page.slice(0, page.lastIndexOf("/") + 1);
  const found = plugin.running ? await dock.call("app/files", { id: plugin.id }).then(parseAppFiles, () => null) : null;
  if (found?.entry === page.slice(dir.length)) {
    const names = found.files.map((f) => dir + f.path);
    return { files: names.map((name) => ({ name, path: joinAbs(plugin.path, name), text: "", truncated: false, binary: false, unread: true })), listed: true };
  }
  const view = await readOne(joinAbs(plugin.path, page));
  return { files: view ? [toFile(page, view)] : [], listed: false };
}

/** 按绝对路径读插件目录里能看到的文件。不存在的跳过；没权限的错往上抛。 */
export async function loadPluginFiles(plugin: PluginDir): Promise<PluginWorkspace> {
  const names = [...KNOWN];
  const files: PluginFile[] = [];
  let page: string | null = null;
  for (const name of names) {
    const view = await readOne(joinAbs(plugin.path, name));
    if (!view) continue;
    const file = toFile(name, view);
    files.push(file);
    if (name !== "source.rhai") continue;
    page = appPage(file.text);
    names.push(...webNames(file.text).filter((extra) => !names.includes(extra)));
  }
  if (!page) return { files, appDir: null, appListed: true };
  const app = await appFiles(plugin, page);
  return { files: [...files, ...app.files], appDir: page.slice(0, page.lastIndexOf("/") + 1), appListed: app.listed };
}

/** 读一个只列了名字的文件。 */
export async function readPluginFile(file: PluginFile): Promise<PluginFile> {
  const view = await readOne(file.path);
  if (!view) throw new Error(`${file.name} 不在了`);
  return toFile(file.name, view);
}

function toFile(name: string, view: FileView): PluginFile {
  const binary = view.kind !== "text";
  return {
    name,
    path: view.path,
    text: binary ? "" : (view.text ?? ""),
    modifiedMs: view.modifiedMs,
    truncated: !!view.truncated,
    binary,
    ...(view.kind === "image" && view.data ? { image: `data:${view.mime ?? "image/png"};base64,${view.data}` } : {}),
  };
}

export function canSavePluginFiles(): boolean {
  return canEditFiles();
}

export function savePluginFile(path: string, text: string, baseModifiedMs?: number): Promise<SavedFile> {
  return saveFileAt(path, text, baseModifiedMs);
}

export { isConflict };

/** 源码里 `host.on("…")` 的字面量，和 plugin.toml 的 `[permissions] http`。说明用，不是安全边界。 */
export function declaredGrants(files: PluginFile[]): { hooks: string[]; http: string[] } {
  const source = files.find((f) => f.name === "source.rhai")?.text ?? "";
  const toml = files.find((f) => f.name === "plugin.toml")?.text ?? "";
  const hooks: string[] = [];
  for (const m of source.matchAll(/host\.on\(\s*"([^"]+)"/g)) {
    if (m[1] && !hooks.includes(m[1])) hooks.push(m[1]);
  }
  const http: string[] = [];
  const block = toml.match(/\[permissions\][\s\S]*?(?=\n\[|$)/);
  const body = block?.[0] ?? "";
  const list = body.match(/http\s*=\s*\[([^\]]*)\]/);
  if (list) {
    for (const m of list[1].matchAll(/"([^"]+)"/g)) {
      if (m[1] && !http.includes(m[1])) http.push(m[1]);
    }
  }
  return { hooks, http };
}
