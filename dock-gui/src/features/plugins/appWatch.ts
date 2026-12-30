// 收哪些 App 的推送（`app/watch`）。同一个 App 可能同时画着几处（会话右侧、插件页、盖在上面的 Spatial），
// 网关按连接只记一份：最后一处收起才退掉，不然关掉一处、别处也跟着收不到了。

import type { DockClient } from "../../dock/client";

const opened = new WeakMap<DockClient, Map<string, number>>();

/** 这一处开着它。回 `[登记, 收起]`：连上（和断线重连）后调登记，卸下时调收起。 */
export function appWatch(client: DockClient, id: string): [watch: () => void, release: () => void] {
  const counts = opened.get(client) ?? new Map<string, number>();
  opened.set(client, counts);
  counts.set(id, (counts.get(id) ?? 0) + 1);
  const tell = (on: boolean) => void client.call("app/watch", { id, on }).catch(() => {});
  const release = () => {
    const left = counts.get(id)! - 1;
    if (left) return void counts.set(id, left);
    counts.delete(id);
    if (client.state === "open") tell(false);
  };
  return [() => tell(true), release];
}
