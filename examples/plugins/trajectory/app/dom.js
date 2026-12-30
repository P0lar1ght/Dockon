// 建元素。内容来自会话，什么都可能有：一律当文字放，不拼 HTML。

/** h("div.row.on", { title, onclick }, 孩子…) */
export function h(spec, props, ...kids) {
  return build(document.createElement(spec.split(".")[0]), spec, props, kids);
}

export function svg(spec, props, ...kids) {
  return build(document.createElementNS("http://www.w3.org/2000/svg", spec.split(".")[0]), spec, props, kids);
}

function build(el, spec, props, kids) {
  const classes = spec.split(".").slice(1).join(" ");
  if (classes) el.setAttribute("class", classes);
  for (const [key, value] of Object.entries(props ?? {})) {
    if (value == null || value === false) continue;
    if (key.startsWith("on")) el.addEventListener(key.slice(2), value);
    else el.setAttribute(key, value === true ? "" : value);
  }
  el.append(...kids.flat().filter((k) => k != null && k !== false));
  return el;
}

/** 16 × 16 的线条图标。 */
const ICONS = {
  down: "M4 6l4 4 4-4",
  up: "M4 10l4-4 4 4",
  close: "M4.2 4.2l7.6 7.6M11.8 4.2l-7.6 7.6",
  check: "M3.4 8.6l3 3 6.2-7",
  copy: "M7 5.4h4.4A1.6 1.6 0 0 1 13 7v4.4a1.6 1.6 0 0 1-1.6 1.6H7a1.6 1.6 0 0 1-1.6-1.6V7A1.6 1.6 0 0 1 7 5.4zM10.4 3H4.6A1.6 1.6 0 0 0 3 4.6v5.8",
  unfold: "M5 6l3-3 3 3M5 10l3 3 3-3",
  fold: "M5 3l3 3 3-3M5 13l3-3 3 3",
  search: "M7 2.8a4.2 4.2 0 1 0 0 8.4 4.2 4.2 0 0 0 0-8.4zM10.2 10.2l3 3",
  warn: "M8 2.9l5.6 9.9H2.4zM8 6.6v2.9M8 11.3v.1",
  user: "M8 2.8a2.6 2.6 0 1 0 0 5.2 2.6 2.6 0 0 0 0-5.2zM3 13.2c.6-2.6 2.5-3.8 5-3.8s4.4 1.2 5 3.8",
  think: "M8 2.4c.5 3.2 1.9 4.8 5.2 5.6-3.3.8-4.7 2.4-5.2 5.6-.5-3.2-1.9-4.8-5.2-5.6 3.3-.8 4.7-2.4 5.2-5.6z",
  say: "M4.8 3h6.4A1.8 1.8 0 0 1 13 4.8v4.4a1.8 1.8 0 0 1-1.8 1.8H7.6l-3 2.4V11A1.8 1.8 0 0 1 3 9.2V4.8A1.8 1.8 0 0 1 4.8 3z",
  bash: "M4.2 3h7.6a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H4.2a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM5 6.4l1.8 1.6L5 9.6M8.6 10h2.6",
  read: "M4 2.8h5l3 3v7.4H4zM9 2.8v3h3",
  write: "M4 2.8h5l3 3v7.4H4zM8 7.4v3.6M6.2 9.2h3.6",
  edit: "M3.2 12.8l.7-2.8 6.5-6.5a1.5 1.5 0 0 1 2.1 2.1L6 12.1z",
  web: "M8 2.6a5.4 5.4 0 1 0 0 10.8A5.4 5.4 0 0 0 8 2.6zM2.7 8h10.6M8 2.6c1.5 1.7 2.2 3.4 2.2 5.4S9.5 11.7 8 13.4C6.5 11.7 5.8 10 5.8 8S6.5 4.3 8 2.6z",
  todo: "M3 4.8l1.2 1.2 2.2-2.4M3 10.6l1.2 1.2 2.2-2.4M8.8 5H13M8.8 10.8H13",
  agent: "M5 5.2h6a2 2 0 0 1 2 2v3.6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7.2a2 2 0 0 1 2-2zM8 5.2V2.8M6.2 8.6v.7M9.8 8.6v.7",
  plug: "M6 2.8v3M10 2.8v3M4.4 5.8h7.2v2a3.6 3.6 0 0 1-7.2 0zM8 11.4v2",
  ask: "M8 2.6a5.4 5.4 0 1 0 0 10.8A5.4 5.4 0 0 0 8 2.6zM6.4 6.5a1.7 1.7 0 1 1 2.5 1.5c-.6.3-.9.7-.9 1.2M8 11v.1",
  permit: "M8 2.6l4.6 1.7v3.5c0 2.7-1.8 4.6-4.6 5.6-2.8-1-4.6-2.9-4.6-5.6V4.3z",
  lead: "M8 2.8l5.4 2.8L8 8.4 2.6 5.6zM2.8 8.3L8 11l5.2-2.7M2.8 11L8 13.7l5.2-2.7",
  compact: "M8 2.4v3.8M6.2 4.6L8 6.4l1.8-1.8M8 13.6V9.8M6.2 11.4L8 9.6l1.8 1.8M3 8h10",
  note: "M3.4 3.4h9.2v6.2l-3 3H3.4zM9.6 12.6v-3h3",
  flow: "M4.4 2.8a1.6 1.6 0 1 0 0 3.2 1.6 1.6 0 0 0 0-3.2zM11.6 10a1.6 1.6 0 1 0 0 3.2 1.6 1.6 0 0 0 0-3.2zM6 4.4h3.6a2 2 0 0 1 2 2V10",
  changes: "M8 3v6M5 6h6M5 12.6h6",
  skill: "M3 3.4h3.4A1.6 1.6 0 0 1 8 5v8a1.6 1.6 0 0 0-1.6-1.6H3zM13 3.4H9.6A1.6 1.6 0 0 0 8 5v8a1.6 1.6 0 0 1 1.6-1.6H13z",
  tool: "M10.9 2.9A3.3 3.3 0 0 0 6.8 7L3 10.9 5.1 13 9 9.2a3.3 3.3 0 0 0 4.1-4.1l-2 2-1.9-.3-.3-1.9z",
  quiet: "M4 8h.1M8 8h.1M12 8h.1",
};
ICONS.system = ICONS.inject = ICONS.lead;
ICONS.subagent = ICONS.agent;
ICONS.workflow = ICONS.flow;

export const icon = (name, cls = "icon") => svg(`svg.${cls}`, { viewBox: "0 0 16 16", "aria-hidden": "true" }, svg("path", { d: ICONS[name] ?? ICONS.tool }));

const COPY_MS = 1200;

/** 复制按钮。沙箱里多半用不了剪贴板接口，而且等它回话之后就不算用户点的了：先走老办法。 */
export function copyButton(text) {
  const button = h("button.ghost", { type: "button", title: "复制", "aria-label": "复制" }, icon("copy"));
  button.onclick = async () => {
    const ok = copyByHand(text()) || (await navigator.clipboard?.writeText(text()).then(() => true, () => false));
    button.replaceChildren(icon(ok ? "check" : "close"));
    setTimeout(() => button.replaceChildren(icon("copy")), COPY_MS);
  };
  return button;
}

function copyByHand(text) {
  const box = h("textarea", { style: "position:fixed;opacity:0" });
  box.value = text;
  document.body.append(box);
  box.select();
  const ok = document.execCommand("copy");
  box.remove();
  return ok;
}
