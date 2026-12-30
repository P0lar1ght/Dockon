// 跟着鼠标的小提示。里面的数在别处都看得到，这里只是省得点开。
import { h } from "./dom.js";

const box = h("div.tip", { role: "tooltip", hidden: true });
document.body.append(box);

export function showTip(event, title, ...lines) {
  box.replaceChildren(h("b", null, title), ...lines.filter(Boolean).map((l) => h("span", null, l)));
  box.hidden = false;
  const { width, height } = box.getBoundingClientRect();
  const left = Math.min(Math.max(8, event.clientX - width / 2), innerWidth - width - 8);
  const above = event.clientY - height - 14;
  box.style.translate = `${left}px ${above < 8 ? event.clientY + 20 : above}px`;
}

export const hideTip = () => {
  box.hidden = true;
};
