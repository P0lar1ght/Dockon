// Dock App 的网页（docs/DOCK-APP.md）：沙箱 iframe + `window.dock`。
//
// 网页要的一切都走它所在的那台 Dock 的连接（本机、远程一样）：文件取来由外壳的 `dockapp://` 吐出，
// 每台 Dock 的每个 App 一个独立的源；函数经 `app/call` 调；不许联网。
//
// 断线不清空页面：等着的调用报 `offline`，连回来先看文件变没变，没变就告诉网页「连上了」
// （它的 `dock.onConnect` 再跑一遍），变了才重载。插件换版走同一条路。

import { useCallback, useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { AlertTriangle } from "lucide-react";
import { isLoopbackUrl, parseAppPush } from "dock-core";
import { RpcError } from "../../dock/client";
import { useDarkTheme } from "../../dock/prefs";
import { useApp, useDockClient } from "../../dock/store";
import { openSite, type AppSite } from "./appSite";
import { appWatch } from "./appWatch";
import { serveBridge, threadsBridge, type BridgeError, type BridgeState } from "./bridge";
import { formatSize } from "../file-preview/bytes";

/** 取得很快就不闪进度条。 */
const SHOW_PROGRESS_MS = 300;

const failure = (code: string, message: string): BridgeError => ({ code, message });
const errText = (e: unknown) => (e instanceof Error ? e.message.replace(/^[\w/]+: /, "") : String(e));

export function AppPage({ id, title, activeThread, detached }: { id: string; title: string; activeThread: string | null; detached: boolean }) {
  const client = useDockClient();
  const { remote } = useApp();
  const theme = useDarkTheme() ? "dark" : "light";
  const [site, setSite] = useState<AppSite | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);
  const [connected, setConnected] = useState(client.state === "open");
  const frame = useRef<HTMLIFrameElement>(null);
  const post = useCallback((msg: Record<string, unknown>) => frame.current?.contentWindow?.postMessage({ dockBridge: 1, ...msg }, "*"), []);

  const state: BridgeState = { activeThread, theme, connected, host: { name: remote?.name ?? "本机", remote: remote !== null } };
  // 回调里读最新的，不为它们重载网页。
  const live = useRef({ state, site });
  live.current = { state, site };

  // 取文件、摆好。连回来、插件换版也走这里：文件没变就只告诉网页「连上了」。
  // 可能同时有两次在取（取到一半插件又换版了）：先发的后到就不要了，别拿旧的盖掉新的。
  const turns = useRef({ started: 0, applied: 0 });
  const load = useCallback(async () => {
    const from = performance.now();
    const turn = ++turns.current.started;
    try {
      const next = await openSite(client, id, live.current.state, live.current.site?.rev ?? null, (done, total) => {
        if (performance.now() - from > SHOW_PROGRESS_MS) setProgress({ done, total });
      });
      if (turn < turns.current.applied) return;
      turns.current.applied = turn;
      if (next) setSite(next);
      else post({ push: "connection", payload: true });
      setError(null);
    } catch (e) {
      // 断线了：连回来会再来一遍。页面已经开着的，插件正在换版时一时找不到它也不清掉。
      if (client.state === "open" && !live.current.site) setError(errText(e));
    } finally {
      setProgress(null);
    }
  }, [client, id, post]);

  // 开着就收推送；断线后那条登记没了，连回来再登记。
  useEffect(() => {
    const [watch, release] = appWatch(client, id);
    const start = () => {
      setConnected(true);
      watch();
      void load();
    };
    // 没连着就先等：`call` 自己会等连上。
    if (client.state === "open") start();
    const offState = client.onState((s) => {
      if (s === "open") return start();
      if (s !== "closed") return;
      setConnected(false);
      post({ push: "connection", payload: false });
    });
    const offPush = client.onNotification((n) => {
      if (n.method === "surface/changed" && n.params.id === id) return void load();
      const push = parseAppPush(n.method, n.params);
      if (push?.kind !== "events" || push.id !== id) return;
      if (push.events.length) post({ push: "app", payload: push.events });
      // 丢过几条：让网页整份重取，别停在半截。
      if (push.dropped) post({ push: "connection", payload: true });
    });
    return () => {
      offState();
      offPush();
      release();
    };
  }, [client, id, load, post]);

  // 网页加载完（第一次，或者它自己翻到另一页）：放进 HTML 的那份可能已经旧了，补一遍现在的。
  const settle = () => {
    const now = live.current.state;
    post({ push: "activeThread", payload: now.activeThread });
    post({ push: "theme", payload: now.theme });
    if (!now.connected) post({ push: "connection", payload: false });
  };
  useEffect(() => void post({ push: "activeThread", payload: activeThread }), [activeThread, post]);
  useEffect(() => void post({ push: "theme", payload: theme }), [theme, post]);

  useEffect(() => {
    const threads = threadsBridge(client, detached, () => live.current.state.activeThread, post);
    const handle = async (method: string, params: Record<string, unknown>): Promise<unknown> => {
      if (method === "open") return openLink(String(params.url ?? ""), live.current.state.host.remote);
      if (method !== "app.call") {
        const known = threads.handle(method, params);
        if (known) return known;
        throw failure("no_method", `window.dock 没有 ${method}`);
      }
      if (client.state !== "open") throw failure("offline", "和 Dock 断开了");
      try {
        const { name, args } = params;
        const threadId = live.current.state.activeThread;
        const clicked = params.clicked !== false;
        return (await client.call<{ result: unknown }>("app/call", { id, name, args, clicked, ...(threadId ? { threadId } : {}) })).result;
      } catch (e) {
        // 不是网关回的错，就是话没说完线断了：这次调用可能已经执行。
        throw e instanceof RpcError ? failure(e.code ?? "error", e.body.message) : failure("offline", "和 Dock 断开了");
      }
    };
    const stop = serveBridge(() => frame.current, handle);
    return () => {
      stop();
      threads.dispose();
    };
  }, [client, id, detached, post]);

  if (error) {
    return (
      <div className="flex flex-1 items-start justify-center p-6 pt-24">
        <div className="enter-fade flex w-full max-w-[370px] flex-col items-center gap-2 rounded-xl border border-line-strong bg-white px-6 py-7 text-center">
          <AlertTriangle size={24} className="text-[#c93400]" />
          <span className="text-[14px] font-semibold text-ink">界面打不开</span>
          <span className="text-xs text-ink-4">{error}</span>
          <button type="button" onClick={() => void load()} className="motion-colors mt-2 flex h-8 items-center rounded-lg bg-ink px-4 text-xs font-medium text-white hover:bg-ink-2">
            重试
          </button>
        </div>
      </div>
    );
  }
  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {!connected && (
        <div role="status" className="enter-fade shrink-0 border-b border-line-soft bg-fill px-4 py-1.5 text-center text-xs text-ink-3">
          和{remote ? `「${remote.name}」` : " Dock "}断开了，连上会自动继续
        </div>
      )}
      {!site && (
        <div className="flex flex-1 flex-col gap-3 p-4">
          <div className="h-24 animate-pulse rounded-lg bg-fill" />
          {progress && (
            <span className="text-xs text-ink-4">
              正在{remote ? `从「${remote.name}」` : ""}取界面 {formatSize(progress.done)} / {formatSize(progress.total)}
            </span>
          )}
        </div>
      )}
      {site && (
        <iframe
          ref={frame}
          title={title}
          src={site.src}
          onLoad={settle}
          // 源和 GUI 不同（dockapp://…），给 allow-same-origin 也碰不到 GUI；网页因此有自己的存储。
          sandbox="allow-scripts allow-same-origin allow-forms"
          className="enter-fade h-full w-full flex-1 border-0 bg-pane"
        />
      )}
    </div>
  );
}

/** `dock.open`：系统浏览器在这台 Mac 上，远程那台的 localhost 打不开。 */
async function openLink(url: string, remote: boolean): Promise<null> {
  if (!/^(https?:\/\/|mailto:)/i.test(url)) throw failure("bad_url", "只能打开 http、https、mailto 链接");
  if (remote && isLoopbackUrl(url)) throw failure("unreachable", `${url} 在远程那台机器上，本机打不开`);
  await openUrl(url);
  return null;
}
