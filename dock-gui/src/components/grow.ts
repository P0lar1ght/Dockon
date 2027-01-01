// 浮层从触发它的按钮里长出来、收起时缩回去（玻璃材质；平面照旧用 pop-in 轻轻放大）。
//
// 动的是玻璃片本身的四条边（styles.css 的 `.glass-grow`）：开始时和按钮一样大、一样圆，长到浮层的大小；
// 内容等长得差不多了再淡入。浮层自己不缩放、不动透明度：缩放会把圆角和字拉变形，
// 透明度会让玻璃取不到底下的画面，动画那一会儿变成一块空的。

import { useLayoutEffect, useState, type RefObject } from "react";

/** 缩回去的时长：和 styles.css 的 --grow-out 一致，到点才卸下来。 */
const SHRINK_MS = 240;
/** 刚打开的这一会儿不认点击：盖在按钮上的菜单，双击按钮会点中正好在指针底下的那一项。 */
const ARM_MS = 280;

const isGlass = () => document.documentElement.dataset.material === "glass";

/** 四条边离浮层的边多远（像素）时正好盖住 `anchor`，写成 CSS 变量给动画用。 */
function aim(anchor: HTMLElement, panel: HTMLElement) {
  const button = anchor.matches("button") ? anchor : (anchor.querySelector("button") ?? anchor);
  const a = button.getBoundingClientRect();
  const p = panel.getBoundingClientRect();
  // 「界面字号」是 #root 上的 zoom：量到的是放大后的像素，写回去要除掉。
  const zoom = (panel as HTMLElement & { currentCSSZoom?: number }).currentCSSZoom ?? 1;
  const set = (name: string, px: number) => panel.style.setProperty(name, `${px / zoom}px`);
  set("--from-t", a.top - p.top);
  set("--from-r", p.right - a.right);
  set("--from-b", p.bottom - a.bottom);
  set("--from-l", a.left - p.left);
  set("--from-radius", Math.min(a.height / 2, parseFloat(getComputedStyle(button).borderTopLeftRadius) || 0));
}

/**
 * `present`：浮层要不要还挂着（收起时多留一会儿，缩完再卸）。`bind` 摊在浮层最外层（带 `glass-popover`）；
 * `placed` 变了（按按钮摆好位置）就重新量。
 *
 * 动画靠 `data-grow` 起，量完才挂上：WebKit 在动画开始时就把关键帧里的变量定死，之后再改不认。
 */
export function useGrow(
  open: boolean,
  anchor: RefObject<HTMLElement | null>,
  panel: RefObject<HTMLElement | null>,
  placed: unknown = true,
) {
  const [present, setPresent] = useState(open);
  const [armedAt, setArmedAt] = useState(0);
  if (open && !present) {
    setPresent(true);
    setArmedAt(performance.now() + ARM_MS);
  }

  useLayoutEffect(() => {
    if (!placed || !anchor.current || !panel.current) return;
    aim(anchor.current, panel.current);
    panel.current.dataset.grow = open ? "in" : "out";
  }, [open, present, placed, anchor, panel]);

  useLayoutEffect(() => {
    if (open || !present) return;
    if (!isGlass()) {
      setPresent(false);
      return;
    }
    const t = window.setTimeout(() => setPresent(false), SHRINK_MS);
    return () => window.clearTimeout(t);
  }, [open, present]);

  return {
    present,
    bind: {
      inert: !open,
      onClickCapture: (e: { preventDefault(): void; stopPropagation(): void }) => {
        if (!isGlass() || performance.now() >= armedAt) return;
        e.preventDefault();
        e.stopPropagation();
      },
    },
  };
}
