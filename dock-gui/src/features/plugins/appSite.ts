// Dock App 的网页文件：从它所在的那台 Dock 取来，交给外壳的 `dockapp://` 协议。
//
// 可能连着远程的 Dock，所以：
// - 先要清单（路径 + 内容哈希），只取没有的；取过的按哈希留在内存里，插件换版只取变了的；
// - 切成小块、几块一起取：不逐个等来回，路上的又不多，同一条连接上的聊天插得进来；
// - 每台 Dock 的每个 App 一个独立的源：本机和远程装了同一个插件，浏览器存储也不共用。

import { invoke } from "@tauri-apps/api/core";
import { parseAppChunk, parseAppFiles, type AppFile } from "dock-core";
import type { DockClient } from "../../dock/client";
import { withBridge, type BridgeState } from "./bridge.ts";

/** 一块多大：3 的倍数，几块的 base64 能直接接起来，不用解开再编。 */
const CHUNK = 96 * 1024;
/** 几块一起取。 */
const PARALLEL = 6;
/** 内存里最多留多少（base64 字符）。 */
const MAX_CACHE = 96 * 1024 * 1024;

const cache = new Map<string, string>();
let cached = 0;

function remember(hash: string, data: string) {
  if (cache.has(hash)) return;
  cache.set(hash, data);
  cached += data.length;
  for (const [old, value] of cache) {
    if (cached <= MAX_CACHE || old === hash) break;
    cache.delete(old);
    cached -= value.length;
  }
}

/**
 * App 网页的规矩：只能用自己目录里的文件，不许联网。
 * `connect-src 'self'` 是给 `fetch("data.json")` 读自己的文件用的。
 */
const CSP =
  "default-src 'none'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' data: blob:; connect-src 'self' data: blob:; " +
  "worker-src 'self' blob:; form-action 'none'; base-uri 'none'";

export interface AppSite {
  src: string;
  /** 内容版本：入口和文件都没变就一样。 */
  rev: string;
}

/** 取来并摆好，回能放进 iframe 的地址。`since` 是现在这份的版本：没变就回 `null`，不重载网页。 */
export async function openSite(
  client: DockClient,
  id: string,
  state: BridgeState,
  since: string | null,
  onProgress: (done: number, total: number) => void,
): Promise<AppSite | null> {
  const listed = parseAppFiles(await client.call("app/files", { id }));
  if (!listed) throw new Error("插件没有给出网页");
  // 入口也算进去：插件只把 `page` 换成另一个网页时，文件一个都没变。
  const rev = await digest([listed.entry, ...listed.files.map((f) => `${f.path}\n${f.hash}`)].join("\n"));
  if (rev === since) return null;
  const files = await fetchAll(client, id, listed.files, onProgress);
  const origin = await originOf(client.gatewayId, id);
  const put = (file: AppFile, data: string) => invoke("dock_app_put", { origin, rev, path: file.path, mime: file.mime, data });
  for (const file of listed.files) {
    const data = files.get(file.hash)!;
    const isPage = file.mime.startsWith("text/html");
    await put(file, isPage ? encode(withBridge(decode(data), CSP, state, true)) : data);
  }
  const src = await invoke<string>("dock_app_open", { origin, rev, entry: listed.entry, csp: CSP });
  return { src, rev };
}

/** 正在取的文件：哈希 → 取到多少了、好了没。同一个文件只取一遍，谁都等这一份。 */
interface Fetching {
  size: number;
  done: number;
  data: Promise<string>;
}
const fetching = new Map<string, Fetching>();
/** 有一块到了：正在等的各自算自己的进度。 */
const arrived = new Set<() => void>();
/** 每条连接上正在路上的块：满了就排队。 */
const lanes = new WeakMap<DockClient, { free: number; waiting: (() => void)[] }>();

async function inLane<T>(client: DockClient, run: () => Promise<T>): Promise<T> {
  const lane = lanes.get(client) ?? { free: PARALLEL, waiting: [] };
  lanes.set(client, lane);
  if (lane.free > 0) lane.free -= 1;
  else await new Promise<void>((go) => lane.waiting.push(go));
  try {
    return await run();
  } finally {
    const next = lane.waiting.shift();
    if (next) next();
    else lane.free += 1;
  }
}

function fetchFile(client: DockClient, id: string, f: AppFile): Fetching {
  const running = fetching.get(f.hash);
  if (running) return running;
  // 大小清单里有，一次切好：大文件的块也能几块一起走。
  const count = Math.max(1, Math.ceil(f.size / CHUNK));
  const chunk = async (i: number) => {
    const offset = i * CHUNK;
    const got = parseAppChunk(await inLane(client, () => client.call("app/read", { id, path: f.path, offset, length: CHUNK })));
    // 清单之后文件又变了：别拼出一半新一半旧的。
    if (got.eof !== (i === count - 1)) throw new Error(`${f.path} 正在变，稍后再试`);
    job.done += Math.min(CHUNK, f.size - offset);
    arrived.forEach((tell) => tell());
    return got.data;
  };
  const job: Fetching = { size: f.size, done: 0, data: Promise.resolve("") };
  job.data = Promise.all(Array.from({ length: count }, (_, i) => chunk(i)))
    .then((chunks) => {
      const data = chunks.join("");
      remember(f.hash, data);
      return data;
    })
    .finally(() => fetching.delete(f.hash));
  fetching.set(f.hash, job);
  return job;
}

async function fetchAll(client: DockClient, id: string, files: AppFile[], onProgress: (done: number, total: number) => void): Promise<Map<string, string>> {
  const have = new Map<string, string>();
  const jobs = new Map<string, Fetching>();
  for (const f of files) {
    const hit = cache.get(f.hash);
    if (hit !== undefined) have.set(f.hash, hit);
    else if (!jobs.has(f.hash)) jobs.set(f.hash, fetchFile(client, id, f));
  }
  if (!jobs.size) return have;
  const sum = (key: "size" | "done") => [...jobs.values()].reduce((n, j) => n + j[key], 0);
  const tell = () => onProgress(sum("done"), sum("size"));
  arrived.add(tell);
  try {
    await Promise.all([...jobs].map(async ([hash, job]) => have.set(hash, await job.data)));
  } finally {
    arrived.delete(tell);
  }
  return have;
}

const decode = (base64: string) => new TextDecoder().decode(Uint8Array.from(atob(base64), (c) => c.charCodeAt(0)));

function encode(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let out = "";
  for (let i = 0; i < bytes.length; i += 0x8000) out += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(out);
}

async function digest(text: string): Promise<string> {
  const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(hash).subarray(0, 8)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** 源键：App id 加上「哪台 Dock」的指纹，能当主机名的一段。 */
async function originOf(gatewayId: string | null, id: string): Promise<string> {
  const slug = id.replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "") || "app";
  return `${slug}-${(await digest(`${gatewayId ?? "local"}\n${id}`)).slice(0, 8)}`;
}
