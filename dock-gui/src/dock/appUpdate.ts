// App 自动升级的状态（src-tauri/src/updater.rs）：后台查到新版会先下好，这里只负责显示和「重启以更新」。
// 不在 Tauri 里（无头测试的 Chrome）就一直是 disabled。

import { useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type AppUpdateStatus =
  | { state: "disabled"; reason: string }
  | { state: "idle" }
  | { state: "checking" }
  | { state: "upToDate"; checkedMs: number }
  | { state: "downloading"; version: string; percent: number | null }
  // withdrawn：正在跑的这版被撤回了（发布后发现问题），这次是退回 version。
  | { state: "ready"; version: string; notes: string | null; withdrawn: string | null }
  | { state: "failed"; message: string };

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

let current: AppUpdateStatus = inTauri ? { state: "idle" } : { state: "disabled", reason: "不在桌面 App 里" };
const subs = new Set<() => void>();
let started = false;

function set(next: AppUpdateStatus) {
  current = next;
  subs.forEach((f) => f());
}

function start() {
  if (started || !inTauri) return;
  started = true;
  void listen<AppUpdateStatus>("app-update", (e) => set(e.payload)).catch(() => {});
  void invoke<AppUpdateStatus>("app_update_status").then(set, () => {});
}

function subscribe(f: () => void) {
  start();
  subs.add(f);
  return () => subs.delete(f);
}

export function useAppUpdate(): AppUpdateStatus {
  return useSyncExternalStore(subscribe, () => current);
}

/** 现在查一次（有新版会接着在后台下载）。 */
export async function checkAppUpdate(): Promise<void> {
  if (!inTauri) return;
  set(await invoke<AppUpdateStatus>("app_update_check"));
}

/** 正常退出、装上下好的新版、再打开。 */
export function restartToUpdate(): Promise<void> {
  return invoke("app_update_restart");
}

/** 正常退出，退出时装上下好的新版（不重新打开）。 */
export function quitToUpdate(): Promise<void> {
  return invoke("app_update_quit");
}

/** 这一版完整的更新说明（GitHub Release 页）。 */
export function releasePage(version: string): string {
  return `https://github.com/P0lar1ght/Dockon/releases/tag/v${version}`;
}
