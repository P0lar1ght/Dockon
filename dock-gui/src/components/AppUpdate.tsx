// App 自动升级的两处入口（状态见 dock/appUpdate.ts）：
// - 侧栏左下的「更新」小药丸：新版下好了才出现，点了重启装上；有会话在跑先要再点一次确认。
// - 设置 → 关于里的「App 更新」一行：当前状态 + 「检查更新」。
// - 空闲提示（IdleUpdatePrompt，只挂在主窗口）：新版下好后没会话在跑、10 分钟没人动，弹「退出并安装」。
//   按钮不带默认焦点：正在打字时弹出来，一个回车不该把 App 关掉。
// - 更新内容（notes，打包时从 CHANGELOG 提炼的几行）在弹窗和悬停说明里，完整的链到 Release 页。
// - 当前版本被撤回（withdrawn）：下好的是上一版，文案改成「换回」。

import { useEffect, useRef, useState } from "react";
import { ArrowUpCircle, LoaderCircle, RotateCcw } from "lucide-react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  checkAppUpdate,
  quitToUpdate,
  releasePage,
  restartToUpdate,
  useAppUpdate,
  type AppUpdateStatus,
} from "../dock/appUpdate";
import { IdleTracker } from "../dock/idleUpdate";
import { useGateways } from "../dock/store";
import { Modal } from "./settings/ui";

/**
 * 本机 Dock 上有没有会话在跑或在等人。退出 App 只会收掉本机这台；看着远程时前台 store 是远端的，
 * 所以不看 `useApp()`，看本机那台网关的 attention。
 */
function useLocalBusy(): boolean {
  const local = useGateways().entries.find((e) => e.id === "local");
  return local?.attention === "running" || local?.attention === "waiting";
}

/** 确认态停多久（毫秒）。 */
const CONFIRM_FOR = 4000;

export function UpdateButton() {
  const status = useAppUpdate();
  const busy = useLocalBusy();
  const [confirm, setConfirm] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!confirm) return;
    const t = setTimeout(() => setConfirm(false), CONFIRM_FOR);
    return () => clearTimeout(t);
  }, [confirm]);
  if (status.state !== "ready") return null;
  const go = () => {
    if (busy && !confirm) {
      setConfirm(true);
      return;
    }
    restartToUpdate().catch((e) => setError(String(e)));
  };
  // 侧栏底部很窄：字短，细节放在悬停说明里。
  const back = status.withdrawn != null;
  const label = confirm ? "仍然重启？" : back ? "重启换回" : "重启更新";
  const tip = confirm
    ? "本机有会话正在跑或在等你，重启会打断它们。再点一次重启。"
    : back
      ? `当前的 v${status.withdrawn} 发布后发现了问题、已撤回。v${status.version} 已下载好，重启就换回去`
      : `Dock v${status.version} 已下载好，重启后生效${status.notes ? `\n\n${status.notes}` : ""}`;
  return (
    <button
      type="button"
      onClick={go}
      title={error ?? tip}
      className={`pop-in motion-colors flex h-6 shrink-0 items-center gap-1 rounded-full px-2 text-[11.5px] font-medium ${
        confirm ? "bg-[#ff9f0a1f] text-[light-dark(#c93400,#ffb340)]" : "bg-[#0a84ff14] text-accent hover:bg-[#0a84ff24]"
      }`}
    >
      {back ? (
        <RotateCcw size={12} strokeWidth={2.2} className="shrink-0" />
      ) : (
        <ArrowUpCircle size={13} strokeWidth={2.2} className="shrink-0" />
      )}
      <span className="whitespace-nowrap">{label}</span>
    </button>
  );
}

function describe(s: AppUpdateStatus): string {
  switch (s.state) {
    case "disabled":
      return s.reason;
    case "idle":
      return "还没检查过";
    case "checking":
      return "正在检查…";
    case "upToDate":
      return `已是最新（${new Date(s.checkedMs).toLocaleTimeString()} 检查）`;
    case "downloading":
      return `正在下载 v${s.version}${s.percent == null ? "" : ` · ${s.percent}%`}`;
    case "ready":
      return s.withdrawn
        ? `v${s.withdrawn} 已撤回，v${s.version} 已下载好，重启换回`
        : `v${s.version} 已下载好，重启后生效`;
    case "failed":
      return s.message;
  }
}

/** 设置 → 关于里的一行。 */
export function AppUpdateRow() {
  const status = useAppUpdate();
  const [restartError, setRestartError] = useState<string | null>(null);
  const busy = status.state === "checking" || status.state === "downloading";
  return (
    <span className="flex items-center gap-2">
      <span
        title={status.state === "ready" && !status.withdrawn ? (status.notes ?? undefined) : undefined}
        className={`min-w-0 flex-1 text-[13px] ${status.state === "failed" ? "text-[light-dark(#c93400,#ffb340)]" : "text-ink"}`}
      >
        {restartError ?? describe(status)}
      </span>
      {status.state === "ready" && !status.withdrawn && <NotesLink version={status.version} />}
      {status.state === "ready" ? (
        <button
          type="button"
          onClick={() => restartToUpdate().catch((e) => setRestartError(String(e)))}
          className="motion-colors shrink-0 rounded-md px-2 py-0.5 text-[11.5px] font-medium text-accent hover:bg-[#0a84ff14]"
        >
          {status.withdrawn ? "重启换回" : "重启以更新"}
        </button>
      ) : (
        status.state !== "disabled" && (
          <button
            type="button"
            disabled={busy}
            onClick={() => void checkAppUpdate()}
            className="motion-colors flex shrink-0 items-center gap-1 rounded-md px-2 py-0.5 text-[11.5px] font-medium text-accent hover:bg-[#0a84ff14] disabled:text-ink-4 disabled:hover:bg-transparent"
          >
            {busy && <LoaderCircle size={12} className="animate-spin" />}
            检查更新
          </button>
        )
      )}
    </span>
  );
}

/** 「改了什么」：打开这一版的 Release 页。 */
function NotesLink({ version }: { version: string }) {
  return (
    <button
      type="button"
      onClick={() => void openUrl(releasePage(version)).catch(() => {})}
      className="motion-colors shrink-0 rounded-md px-1.5 py-0.5 text-[11.5px] text-ink-3 hover:bg-hover hover:text-ink"
    >
      改了什么
    </button>
  );
}

/** 多久看一次空不空闲。 */
const IDLE_POLL_MS = 30_000;
const INPUT_EVENTS = ["pointerdown", "pointermove", "keydown", "wheel"] as const;

/** 空闲一阵后问要不要现在退出并安装。 */
export function IdleUpdatePrompt() {
  const status = useAppUpdate();
  const busy = useLocalBusy();
  const ready = status.state === "ready";
  const tracker = useRef<IdleTracker | null>(null);
  tracker.current ??= new IdleTracker(Date.now());
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!ready) return;
    const touch = () => tracker.current!.input(Date.now());
    INPUT_EVENTS.forEach((e) => window.addEventListener(e, touch, { passive: true, capture: true }));
    return () => INPUT_EVENTS.forEach((e) => window.removeEventListener(e, touch, { capture: true }));
  }, [ready]);

  useEffect(() => {
    if (open) return;
    // ready 刚变真的那一刻也要过一遍：tracker 从这时起算空闲。
    const tick = () => {
      if (tracker.current!.shouldPrompt(Date.now(), ready, busy)) setOpen(true);
    };
    tick();
    if (!ready) return;
    const t = setInterval(tick, IDLE_POLL_MS);
    return () => clearInterval(t);
  }, [ready, busy, open]);

  // 开着的时候又有会话跑起来了（定时任务、远端派的活）：就不算空闲了，收起来。
  useEffect(() => {
    if (open && (busy || !ready)) setOpen(false);
  }, [open, busy, ready]);

  if (!open || status.state !== "ready") return null;
  const later = () => {
    setOpen(false);
    setError(null);
    tracker.current!.snooze(Date.now());
  };
  const back = status.withdrawn != null;
  return (
    <Modal onClose={later} width={380}>
      <div className="flex items-center gap-2 text-[15px] font-semibold text-ink">
        {back ? <RotateCcw size={17} className="text-accent" /> : <ArrowUpCircle size={18} className="text-accent" />}
        {back ? `当前的 v${status.withdrawn} 已撤回` : `Dock v${status.version} 已下载好`}
      </div>
      <p className="text-[13px] leading-relaxed text-ink-3">
        {back
          ? `这一版发布后发现了问题。v${status.version} 已下载好，退出并安装就换回去。没有会话在跑，不会打断什么。`
          : "现在退出并安装，下次打开就是新版。没有会话在跑，不会打断什么。"}
      </p>
      {!back && status.notes && (
        <div className="rounded-lg bg-hover px-3 py-2">
          <p className="max-h-40 overflow-auto whitespace-pre-wrap text-[12.5px] leading-relaxed text-ink-2">
            {status.notes}
          </p>
          <button
            type="button"
            onClick={() => void openUrl(releasePage(status.version)).catch(() => {})}
            className="motion-colors mt-1 text-[12px] text-accent hover:underline"
          >
            完整说明
          </button>
        </div>
      )}
      {error && <p className="text-[12.5px] text-[light-dark(#c93400,#ffb340)]">{error}</p>}
      <div className="mt-1 flex justify-end gap-2">
        <button
          type="button"
          onClick={later}
          className="motion-colors rounded-lg px-3 py-1.5 text-[13px] font-medium text-ink-3 hover:bg-hover"
        >
          稍后
        </button>
        <button
          type="button"
          onClick={() => quitToUpdate().catch((e) => setError(String(e)))}
          className="motion-colors rounded-lg bg-accent px-3 py-1.5 text-[13px] font-medium text-white hover:opacity-90"
        >
          退出并安装
        </button>
      </div>
    </Modal>
  );
}
