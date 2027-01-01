// 玻璃材质下对话从窗口顶铺到底，头栏和输入区浮在它上面（styles.css 的 `.chat-float`）。
//
// 头栏、输入区有多高写成那一块的 CSS 变量 --chat-top / --chat-bottom：对话往两头伸这么多，
// 里面再留出同样的空白，停在最底时最后一行正好在输入框上面。平面外观不用这两个变量，照旧上下排开。

import { useCallback, useRef } from "react";

export function useChatFloat() {
  const root = useRef<HTMLElement>(null);
  return { root, top: useInset(root, "--chat-top"), bottom: useInset(root, "--chat-bottom") };
}

/** 量 `node` 的高度写进根节点；换了节点、卸下时跟着换。 */
function useInset(root: React.RefObject<HTMLElement | null>, name: string) {
  return useCallback(
    (node: HTMLElement | null) => {
      if (!node) return;
      const write = () => root.current?.style.setProperty(name, `${node.offsetHeight}px`);
      write();
      const ro = new ResizeObserver(write);
      ro.observe(node);
      return () => {
        ro.disconnect();
        root.current?.style.removeProperty(name);
      };
    },
    [root, name],
  );
}

/** 滚动区顶上被头栏盖住多高（平面外观是 0）：跳到某条消息时要让开。 */
export function coveredTop(scroller: HTMLElement): number {
  return parseFloat(getComputedStyle(scroller).scrollPaddingTop) || 0;
}
