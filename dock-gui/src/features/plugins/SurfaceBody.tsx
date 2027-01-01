// 一个插件面板的正文，不带头栏。右侧面板（PluginPanel）和插件页的「界面」（PluginInterface）画的是同一份。
// 设计：wonder-ui/plugins/ PanelPluginDeploy（dvd）、Busy（gul）、Closed（chi）、Error（now）。
// - 有视图树就画视图；根 stack 最后一行全是按钮 → 固定在面板底部（dock-core splitPanelFooter）。
//   没有视图：画正文文本，声明的动作当底部按钮。
// - 点按钮 / 列表行 → `surface/action`；执行中被点的转圈，同一面板别的都禁用。
// - 拉不到（插件停了 / 画正文出错）：卡片「面板暂时打不开」+ 原因 + 重试。
// - 是 Dock App（`app: true`）：正文是它的网页（AppPage）；自带 web 界面（`web: true`）的是老写法（WebPanel）。

import { useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle } from "lucide-react";
import { splitPanelFooter, type Surface } from "dock-core";
import { useDockClient } from "../../dock/store";
import { AppPage } from "./AppPage";
import { onPluginPush, surfaceAction, surfaceGet } from "./api";
import { RELOAD_GRACE_MS } from "./surfaces";
import { ViewButton, ViewTree } from "./ViewTree";
import { WebPanel } from "./WebPanel";

/** 外面要是 `relative` 的竖排 flex：正文撑满，底部按钮和报错贴着它的边。 */
export function SurfaceBody({
  id,
  threadId,
  detached,
  onTitle,
  onClosed,
}: {
  id: string;
  /** 替哪个会话看；独立窗里是 null。 */
  threadId: string | null;
  /** 在独立窗里：自己有一条连接，可以真订阅会话。 */
  detached: boolean;
  onTitle?: (title: string) => void;
  /** 插件关了它（动作回 closed），或者面板没了。 */
  onClosed: () => void;
}) {
  const client = useDockClient();
  const [surface, setSurface] = useState<Surface | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  /** 拉到过的那份：没拉到过的报错，拉到过又没了的是被关了。 */
  const last = useRef<Surface | null>(null);
  const grace = useRef(0);
  // 几次拉取可能同时在路上：先发的后到就不要了，别拿旧的盖掉新的。
  const turns = useRef({ started: 0, applied: 0 });
  // 每次界面重画都可能换个新的：放进 ref，别让面板跟着重拉（连着远程时每次都是一个来回）。
  const outer = useRef({ onTitle, onClosed });
  outer.current = { onTitle, onClosed };

  const show = useCallback((s: Surface) => {
    last.current = s;
    setSurface(s);
    outer.current.onTitle?.(s.title);
  }, []);
  const closed = useCallback(() => outer.current.onClosed(), []);

  const load = useCallback(
    (final = false) => {
      const turn = ++turns.current.started;
      surfaceGet(id, client).then(
        (s) => {
          if (!s || turn < turns.current.applied) return;
          turns.current.applied = turn;
          window.clearTimeout(grace.current);
          show(s);
          setError(null);
        },
        (e: unknown) => {
          if (turn < turns.current.applied) return;
          const message = e instanceof Error ? e.message.replace(/^[\w/]+: /, "") : String(e);
          // 断线了：已经画出来的留着，连回来再拉（下面的 onState）。
          if (last.current && client.state !== "open") return;
          if (!last.current || !/没有面板/.test(message)) return setError(message);
          // 开着的面板被注销了：App 的插件换版时会先卸下再装上，缓一会儿再当它关了。
          if (final || !last.current.app) return closed();
          window.clearTimeout(grace.current);
          grace.current = window.setTimeout(() => load(true), RELOAD_GRACE_MS);
        },
      );
    },
    [id, client, show, closed],
  );

  useEffect(() => {
    load();
    const off = onPluginPush((p) => p.kind === "surface" && p.id === id && load(), client);
    const offState = client.onState((s) => s === "open" && load());
    return () => {
      off();
      offState();
      window.clearTimeout(grace.current);
    };
  }, [id, client, load]);

  const act = async (action: string) => {
    setBusy(action);
    try {
      const r = await surfaceAction(id, action, client);
      if (r.surface) {
        // 动作做完那一刻的样子：比还在路上的都新。
        turns.current.applied = ++turns.current.started;
        show(r.surface);
      }
      if (r.closed) closed();
    } catch (e) {
      setError(e instanceof Error ? e.message.replace(/^[\w/]+: /, "") : String(e));
    } finally {
      setBusy(null);
    }
  };

  if (error && !surface) {
    return (
      <div className="flex flex-1 items-start justify-center p-6 pt-24">
        <div className="enter-fade flex w-full max-w-[370px] flex-col items-center gap-2 rounded-xl border border-line-strong bg-white px-6 py-7 text-center">
          <AlertTriangle size={24} className="text-[#c93400]" />
          <span className="text-[14px] font-semibold text-ink">面板暂时打不开</span>
          <span className="text-xs text-ink-4">{error}</span>
          <button type="button" onClick={() => load()} className="motion-colors mt-2 flex h-8 items-center rounded-lg bg-ink px-4 text-xs font-medium text-white hover:bg-ink-2">
            重试
          </button>
        </div>
      </div>
    );
  }

  const failed = error && (
    <div className="enter-fade absolute inset-x-3 bottom-16 rounded-lg border border-[#fecaca] bg-[#fef2f2] px-3 py-2 text-xs text-[#d70015]">{error}</div>
  );
  // 有网页的整块交给它（终端那边照旧画视图 / 正文）。
  if (surface?.app || surface?.web) {
    return (
      <>
        {surface.app ? (
          <AppPage id={id} title={surface.title} activeThread={threadId} detached={detached} />
        ) : (
          <WebPanel surfaceId={id} activeThread={threadId} detached={detached} onClosed={closed} />
        )}
        {failed}
      </>
    );
  }

  let body: React.ReactNode = <div className="h-24 animate-pulse rounded-lg bg-fill" />;
  let footer: React.ReactNode = null;
  if (surface?.view) {
    const parts = splitPanelFooter(surface.view);
    body = <ViewTree node={parts.body} onAction={act} busy={busy} />;
    if (parts.footer) {
      footer = parts.footer.children.map(
        (b, i) => b.type === "button" && <ViewButton key={i} label={b.label} action={b.action} style={b.style} onAction={act} busy={busy} />,
      );
    }
  } else if (surface) {
    body = <pre className="whitespace-pre-wrap break-words font-sans text-[13px] leading-normal text-ink">{surface.body}</pre>;
    if (surface.actions.length > 0) {
      footer = surface.actions.map((a, i) => (
        <ViewButton key={a.id} label={a.label} action={a.id} style={i === surface.actions.length - 1 ? "primary" : "secondary"} onAction={act} busy={busy} />
      ));
    }
  }
  return (
    <>
      <div className="thin-scroll min-h-0 flex-1 overflow-auto px-4 py-3">{body}</div>
      {footer && <div className="flex shrink-0 items-center justify-end gap-2 border-t border-line-soft px-4 py-3">{footer}</div>}
      {failed}
    </>
  );
}

/** 插件页里的「界面」：同一个面板，会话用主窗口正在看的那个。插件想关它也不收，只是照新的重画。 */
export function PluginInterface({ pluginId, threadId }: { pluginId: string; threadId: string | null }) {
  return (
    <div className="enter-fade relative flex min-h-0 min-w-0 flex-1 flex-col glass-through bg-[#fafafa]">
      <SurfaceBody id={pluginId} threadId={threadId} detached={false} onClosed={() => {}} />
    </div>
  );
}
