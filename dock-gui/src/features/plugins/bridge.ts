// 插件网页里的 `window.dock`：放进每个 HTML 的那段脚本、颜色变量，和这边怎么回它。
// 两种网页共用：老的 web 面板（WebPanel.tsx）和 Dock App（AppPage.tsx，docs/DOCK-APP.md）。
//
// 网页在沙箱 iframe 里，和桌面端只有 postMessage 一条路：
//   网页 → { dockBridge: 1, id, method, params }，这边 → { dockBridge: 1, id, result | error }
//   这边推 → { dockBridge: 1, push: "event" | "events" | "app" | "connection" | "theme" | "activeThread", payload }

import type { DockClient } from "../../dock/client";

/** 网页一打开就知道的事；之后变了走推送。 */
export interface BridgeState {
  /** 主窗口当前会话；独立窗里是 null。 */
  activeThread: string | null;
  theme: "light" | "dark";
  connected: boolean;
  /** 连的是哪台 Dock。 */
  host: { name: string; remote: boolean };
}

/** 给网页的错误：`code` 给程序认，`message` 给人看。 */
export interface BridgeError {
  code: string;
  message: string;
}

/** 给插件用的设计变量（和 GUI 同一套颜色），深浅主题各一份。 */
const BASE_CSS = `
:root {
  --dock-bg: #fafafa; --dock-surface: #ffffff; --dock-fill: #f0f0f2; --dock-hover: #ededf0; --dock-selected: #e8e8ec;
  --dock-line: #e5e5ea; --dock-line-soft: #ececf0;
  --dock-ink: #1c1c1e; --dock-ink-2: #3a3a3c; --dock-ink-3: #636366; --dock-ink-4: #8e8e93; --dock-ink-5: #c7c7cc;
  --dock-accent: #0a84ff; --dock-success: #248a3d; --dock-warning: #c93400; --dock-danger: #d70015;
  --dock-font: -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Helvetica Neue", sans-serif;
  --dock-mono: ui-monospace, "SF Mono", SFMono-Regular, Menlo, monospace;
}
html, body { margin: 0; background: var(--dock-bg); color: var(--dock-ink); font: 13px/1.5 var(--dock-font); }
`;
const DARK_CSS = `
:root[data-theme="dark"] {
  color-scheme: dark;
  --dock-bg: #1c1c1e; --dock-surface: #262629; --dock-fill: #2e2e32; --dock-hover: #323236; --dock-selected: #3a3a3f;
  --dock-line: #3a3a3e; --dock-line-soft: #2e2e31;
  --dock-ink: #f2f2f5; --dock-ink-2: #d6d6db; --dock-ink-3: #a6a6ad; --dock-ink-4: #85858c; --dock-ink-5: #5a5a60;
  --dock-accent: #409cff; --dock-success: #6cd38a; --dock-warning: #ffad66; --dock-danger: #ff8a80;
}
`;

const BRIDGE_JS = `
(() => {
  let seq = 0;
  const pending = new Map();
  const listeners = new Map();
  const connect = new Set();
  const on = (name, fn) => {
    if (!listeners.has(name)) listeners.set(name, new Set());
    listeners.get(name).add(fn);
    return () => listeners.get(name).delete(fn);
  };
  const run = (fn, ...args) => { try { const r = fn(...args); if (r && r.catch) r.catch((e) => console.error(e)); } catch (e) { console.error(e); } };
  const fire = (name, payload) => [...(listeners.get(name) || [])].forEach((fn) => run(fn, payload));
  const ask = (method, params) => {
    const id = ++seq;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      try {
        // 先过一遍 JSON：函数、DOM 这些传不过去的，在这里就报清楚。
        parent.postMessage({ dockBridge: 1, id, method, params: JSON.parse(JSON.stringify(params || {})) }, "*");
      } catch (e) {
        pending.delete(id);
        reject(e);
      }
    });
  };
  const dock = {
    ...INIT,
    call: ask,
    on,
    app: {
      // 顺带说一声是不是用户刚点的：网页自己打开时、定时调的，叫醒 AI 要限次数。认不出来的（老 WebKit）当成是。
      call: (name, args) => ask("app.call", { name, args, clicked: globalThis.navigator?.userActivation?.isActive ?? true }),
      on: (name, fn) => on("app:" + name, fn),
    },
    onConnect(fn) {
      connect.add(fn);
      if (dock.connected) run(fn);
      return () => connect.delete(fn);
    },
    open: (url) => ask("open", { url: String(url) }),
  };
  const apply = {
    activeThread: (v) => { dock.activeThread = v; },
    theme: (v) => { dock.theme = v; document.documentElement.dataset.theme = v; },
    connection: (v) => { dock.connected = v; },
  };
  apply.theme(dock.theme);
  addEventListener("message", (e) => {
    const m = e.data;
    if (!m || m.dockBridge !== 1 || e.source !== parent) return;
    if (m.id && pending.has(m.id)) {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (!m.error) return p.resolve(m.result);
      const { code, message } = typeof m.error === "string" ? { message: m.error } : m.error;
      return p.reject(Object.assign(new Error(message), { code }));
    }
    if (m.push === "events") return m.payload.forEach((ev) => fire("event", ev));
    if (m.push === "app") return m.payload.forEach((ev) => fire("app:" + ev.name, ev.data));
    if (apply[m.push]) apply[m.push](m.payload);
    fire(m.push, m.payload);
    if (m.push === "connection" && m.payload) [...connect].forEach((fn) => run(fn));
  });
  window.dock = dock;
})();
`;

/** 把 CSP、颜色变量、桥放进 HTML 的 <head>（没有 <head> 就放最前面）。`dark` = 这种网页跟着深色走。 */
export function withBridge(html: string, csp: string, state: BridgeState, dark: boolean): string {
  // 放在 <script> 里：别让名字里的 </script> 提前收尾。
  const init = JSON.stringify(state).replace(/</g, "\\u003c");
  const css = dark ? BASE_CSS + DARK_CSS : BASE_CSS;
  const head = `<meta http-equiv="Content-Security-Policy" content="${csp.replace(/"/g, "&quot;")}"><meta charset="utf-8"><style>${css}</style><script>${BRIDGE_JS.replace("INIT", () => init)}</script>`;
  // 只认真的 <head>：<header> 也以它开头，注释里也可能写着一个。
  const bare = html.replace(/<!--[\s\S]*?-->/g, (comment) => " ".repeat(comment.length));
  const m = /<head(?:\s[^>]*)?>/i.exec(bare);
  if (m) return html.slice(0, m.index + m[0].length) + head + html.slice(m.index + m[0].length);
  const doctype = /^\s*<!doctype[^>]*>/i.exec(html);
  if (doctype) return `${doctype[0]}<head>${head}</head>${html.slice(doctype[0].length)}`;
  return `<!doctype html><html><head>${head}</head><body>${html}</body></html>`;
}

/** 桥的这一头：收网页发来的请求，交给 `handle`，把结果或错误回过去。返回取消函数。 */
export function serveBridge(
  frame: () => HTMLIFrameElement | null,
  handle: (method: string, params: Record<string, unknown>) => Promise<unknown>,
): () => void {
  const onMessage = (e: MessageEvent) => {
    const win = frame()?.contentWindow;
    const m = e.data as { dockBridge?: number; id?: number; method?: string; params?: Record<string, unknown> };
    if (!win || e.source !== win || m?.dockBridge !== 1 || typeof m.id !== "number") return;
    const reply = (body: { result?: unknown; error?: BridgeError }) => win.postMessage({ dockBridge: 1, id: m.id, ...body }, "*");
    handle(String(m.method), m.params ?? {}).then(
      (result) => reply({ result }),
      (error) => reply({ error: asError(error) }),
    );
  };
  window.addEventListener("message", onMessage);
  return () => window.removeEventListener("message", onMessage);
}

function asError(e: unknown): BridgeError {
  if (e && typeof e === "object" && "code" in e && "message" in e && typeof e.code === "string") {
    return { code: e.code, message: String(e.message).replace(/^[\w/]+: /, "") };
  }
  return { code: "error", message: e instanceof Error ? e.message.replace(/^[\w/]+: /, "") : String(e) };
}

/** 实时事件攒多久发一次给网页（约两帧）。 */
const BATCH_MS = 32;

/**
 * 读会话那几个方法（`threads.*`），两种网页都有。返回处理函数（不归它管的方法回 `undefined`）和取消函数。
 * 实时事件：独立窗自己一条连接，真订阅；主窗口只转发已打开的会话（不往 GUI 的订阅里塞别的）。
 */
export function threadsBridge(client: DockClient, detached: boolean, active: () => string | null, post: (msg: Record<string, unknown>) => void) {
  const watched = new Set<string>();
  // 流式时一个增量一条推送：攒一小会儿一次 postMessage，网页里的桥再逐条派。iframe 和 GUI 同一条
  // 主线程，逐条发就是逐条一个任务。用计时器不用 requestAnimationFrame：窗口藏起来时 rAF 停摆，
  // 攒的会一直涨。
  let batch: unknown[] = [];
  let timer = 0;
  const flush = () => {
    timer = 0;
    const payload = batch;
    batch = [];
    if (payload.length) post({ push: "events", payload });
  };
  const off = client.onNotification((n) => {
    const id = typeof n.params.threadId === "string" ? n.params.threadId : "";
    if (!id || !watched.has(id)) return;
    batch.push({ threadId: id, method: n.method, params: n.params });
    if (!timer) timer = window.setTimeout(flush, BATCH_MS);
  });
  const handle = (method: string, params: Record<string, unknown>): Promise<unknown> | undefined => {
    const threadId = typeof params.threadId === "string" ? params.threadId : "";
    // 同 GUI 侧栏：所有项目的会话（不带 scope 只回当前页）。
    if (method === "threads.list") return client.call("thread/list", { scope: "all" });
    if (method !== "threads.history" && method !== "threads.watch") return undefined;
    if (!threadId) return Promise.reject(new Error("threadId 不能为空"));
    if (method === "threads.history") return client.call("thread/history", { threadId });
    watched.add(threadId);
    if (!detached) return Promise.resolve({ live: threadId === active() });
    return client.call("thread/subscribe", { threadId }).then(() => ({ live: true }));
  };
  const dispose = () => {
    off();
    window.clearTimeout(timer);
  };
  return { handle, dispose };
}
