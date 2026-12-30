// Dock App：插件自己的网页界面（docs/DOCK-APP.md）。外形来自
// `dock-surfaces/dock-gateway/src/handlers/app.rs`。

type Obj = Record<string, unknown>;

const obj = (v: unknown): Obj => (v !== null && typeof v === 'object' && !Array.isArray(v) ? (v as Obj) : {});
const str = (v: unknown): string => (typeof v === 'string' ? v : '');
/** 个数、字节数：不是非负整数的当 0。 */
const count = (v: unknown): number => (Number.isSafeInteger(v) && (v as number) >= 0 ? (v as number) : 0);

/** 网页能用的一个文件。`hash` 没变就不用再取。 */
export interface AppFile {
  path: string;
  size: number;
  hash: string;
  mime: string;
}

export interface AppFiles {
  /** 入口网页的路径。 */
  entry: string;
  files: AppFile[];
}

/** `app/files`；清单里没有入口就是 `null`（没法画）。 */
export function parseAppFiles(result: unknown): AppFiles | null {
  const r = obj(result);
  const files = (Array.isArray(r.files) ? r.files : [])
    .map(obj)
    .map((f) => ({ path: str(f.path), size: count(f.size), hash: str(f.hash), mime: str(f.mime) || 'application/octet-stream' }))
    .filter((f) => f.path && f.hash);
  const entry = str(r.entry);
  return files.some((f) => f.path === entry) ? { entry, files } : null;
}

/** `app/read` 的一块：base64 和是不是到头了。 */
export function parseAppChunk(result: unknown): { data: string; eof: boolean } {
  const r = obj(result);
  return { data: str(r.data), eof: r.eof === true };
}

export interface AppEvent {
  name: string;
  data: unknown;
}

export type AppPush =
  /** 插件推给网页的一批；`dropped` 是攒太多、丢掉的最早那几条。 */
  | { kind: 'events'; id: string; events: AppEvent[]; dropped: number }
  /** 插件请桌面端打开它：正看着 `threadId` 的窗口认领。 */
  | { kind: 'open'; id: string; threadId: string };

export function parseAppPush(method: string, params: unknown): AppPush | null {
  const p = obj(params);
  const id = str(p.id);
  if (!id) return null;
  if (method === 'app/open') return { kind: 'open', id, threadId: str(p.threadId) };
  if (method !== 'app/events') return null;
  const events = (Array.isArray(p.events) ? p.events : [])
    .map(obj)
    .filter((e) => str(e.name))
    .map((e) => ({ name: str(e.name), data: e.data ?? null }));
  return { kind: 'events', id, events, dropped: count(p.dropped) };
}

/**
 * 这个地址指的是不是「这台机器自己」。连着远程 Dock 时插件给的 `localhost` 是远程那台的，
 * 在本机打开的会是另一个东西（或者什么都没有）。
 */
export function isLoopbackUrl(url: string): boolean {
  let host: string;
  try {
    host = new URL(url).hostname.toLowerCase().replace(/^\[|\]$/g, '');
  } catch {
    return false;
  }
  return host === 'localhost' || host.endsWith('.localhost') || host === '::1' || host === '0.0.0.0' || /^127(\.\d+){3}$/.test(host);
}
