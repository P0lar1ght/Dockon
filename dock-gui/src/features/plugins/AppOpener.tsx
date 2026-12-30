// 插件请桌面端打开它的 App（`host.open_app()`）：正看着那个会话的窗口认领，在右侧打开。
// 挂在当前显示的会话上（registerThreadWatcher），不画东西。

import { useEffect, useRef } from "react";
import { parseAppPush } from "dock-core";
import { useDockClient } from "../../dock/store";
import { useFeatureHost } from "../registry";
import { surfaceKind } from "./panelKind";
import { useSurfaces } from "./surfaces";

export function AppOpener({ threadId }: { threadId: string }) {
  const client = useDockClient();
  const host = useFeatureHost();
  const hostRef = useRef(host);
  hostRef.current = host;
  useSurfaces(); // 先把标题记下来：打开那一刻标签行就要写它的名字
  useEffect(
    () =>
      client.onNotification((n) => {
        const push = parseAppPush(n.method, n.params);
        if (push?.kind === "open" && push.threadId === threadId) hostRef.current.openPanel(surfaceKind(push.id));
      }),
    [client, threadId],
  );
  return null;
}
