// 挂着的插件面板（`surface/list`）：插件面板增删走连接级推送 `surface/changed`，收到就重拉。
// 分屏菜单、右侧工具面板、插件页共用这一份。

import { useEffect, useState } from "react";
import type { SurfaceSummary } from "dock-core";
import type { DockClient } from "../../dock/client";
import { useDockClient } from "../../dock/store";
import { onPluginPush, surfaceList } from "./api";

/** 插件换版时会先卸下再装上：找不到它的面板先等这么久，别把开着的界面收了。 */
export const RELOAD_GRACE_MS = 2000;

/** 见过的面板标题，每台 Dock 各记各的：标签行画的时候就要名字，等不了现查。 */
const titles = new WeakMap<DockClient, Map<string, string>>();
export const surfaceTitle = (id: string, client: DockClient) => titles.get(client)?.get(id) ?? id;

/** 还没问到是 `null`；问不到（老 Dock）当没有。 */
function useSurfaceList(): SurfaceSummary[] | null {
  const client = useDockClient();
  const [surfaces, setSurfaces] = useState<SurfaceSummary[] | null>(null);
  useEffect(() => {
    let alive = true;
    const load = () =>
      surfaceList(client).then(
        (list) => {
          const seen = titles.get(client) ?? new Map<string, string>();
          titles.set(client, seen);
          for (const s of list) seen.set(s.id, s.title);
          if (alive) setSurfaces(list);
        },
        () => alive && setSurfaces((old) => old ?? []),
      );
    load();
    const off = onPluginPush((p) => p.kind === "surface" && load(), client);
    return () => {
      alive = false;
      off();
    };
  }, [client]);
  return surfaces;
}

const NONE: SurfaceSummary[] = [];
export const useSurfaces = (): SurfaceSummary[] => useSurfaceList() ?? NONE;

/**
 * 有界面的插件（面板 id 就是插件 id 的：Dock App 都是，自己起了别的 id 的面板不知道归谁，不算）。
 * 还没问到是 `null`。少了的缓一会儿才去掉：换版那一下不闪。
 */
export function usePluginsWithInterface(): ReadonlySet<string> | null {
  const surfaces = useSurfaceList();
  const [ids, setIds] = useState<ReadonlySet<string> | null>(null);
  useEffect(() => {
    if (!surfaces) return;
    const now = new Set(surfaces.map((s) => s.id));
    setIds((old) => new Set([...(old ?? []), ...now]));
    const settle = window.setTimeout(() => setIds(now), RELOAD_GRACE_MS);
    return () => window.clearTimeout(settle);
  }, [surfaces]);
  return ids;
}
