// 插件自带的 web 面板（`surface/web`，docs/PLUGIN-VIEWS.md「web 面板」）：一个 HTML 文件，只读会话。
// 新写的用 Dock App（AppPage.tsx）：多个文件，能调插件的函数。
//
// - iframe 只给 `allow-scripts`（不同源：碰不到本窗口的 DOM、存储、Tauri IPC）；
// - 文档里注入 CSP：不许联网（connect / img / font 只认 data: blob:），脚本样式只能内联；
// - 桥只放行 `threads.*` 几个读方法和本面板的动作（`panel.action` → `surface/action`）。

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useDockClient } from "../../dock/store";
import { surfaceAction, surfaceWeb } from "./api";
import { serveBridge, threadsBridge, withBridge } from "./bridge";

const CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:";

export function WebPanel({
  surfaceId,
  activeThread,
  detached,
  onClosed,
}: {
  surfaceId: string;
  /** 主窗口当前会话；独立窗里是 null。 */
  activeThread: string | null;
  /** 在独立窗里：自己有一条连接，可以真订阅会话。 */
  detached: boolean;
  /** 插件在动作里关了面板。 */
  onClosed: () => void;
}) {
  const client = useDockClient();
  const [html, setHtml] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const frame = useRef<HTMLIFrameElement>(null);
  const live = useRef({ activeThread, onClosed });
  live.current = { activeThread, onClosed };
  const post = useCallback((msg: Record<string, unknown>) => frame.current?.contentWindow?.postMessage({ dockBridge: 1, ...msg }, "*"), []);

  useEffect(() => {
    let alive = true;
    surfaceWeb(surfaceId, client).then(
      (h) => alive && (h === null ? setError("插件没有给出 web 界面") : setHtml(h)),
      (e) => alive && setError(e instanceof Error ? e.message.replace(/^[\w/]+: /, "") : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [surfaceId, client]);

  // 文档只在 HTML 变了时重建；当前会话变化走推送，不重载页面。这种面板的颜色只有浅色一套。
  const doc = useMemo(() => {
    if (html === null) return null;
    const state = { activeThread: live.current.activeThread, theme: "light" as const, connected: true, host: { name: "", remote: false } };
    return withBridge(html, CSP, state, false);
  }, [html]);

  useEffect(() => void post({ push: "activeThread", payload: activeThread }), [activeThread, post]);

  useEffect(() => {
    const threads = threadsBridge(client, detached, () => live.current.activeThread, post);
    const handle = async (method: string, params: Record<string, unknown>): Promise<unknown> => {
      const known = threads.handle(method, params);
      if (known) return known;
      if (method !== "panel.action") throw new Error(`桥不支持 ${method}`);
      const action = typeof params.action === "string" ? params.action : "";
      if (!action) throw new Error("action 不能为空");
      const r = await surfaceAction(surfaceId, action, client);
      if (r.closed) live.current.onClosed();
      return { closed: r.closed };
    };
    const stop = serveBridge(() => frame.current, handle);
    return () => {
      stop();
      threads.dispose();
    };
  }, [client, surfaceId, detached, post]);

  if (error) return <div className="p-4 text-xs text-[#d70015]">web 界面打不开：{error}</div>;
  if (doc === null) return <div className="m-4 h-24 animate-pulse rounded-lg bg-fill" />;
  return (
    <iframe
      ref={frame}
      title="插件 web 面板"
      srcDoc={doc}
      sandbox="allow-scripts"
      className="enter-fade h-full w-full flex-1 border-0 bg-pane"
    />
  );
}
