// 数字、时刻、一行摘要。

export function dur(ms) {
  if (ms == null) return "";
  if (ms < 950) return `${Math.max(0, Math.round(ms))}ms`;
  if (ms < 59_500) return `${(ms / 1000).toFixed(ms < 9_950 ? 1 : 0)}s`;
  const sec = Math.round(ms / 1000);
  const two = (n) => String(n).padStart(2, "0");
  return sec < 3600 ? `${Math.floor(sec / 60)}m${two(sec % 60)}s` : `${Math.floor(sec / 3600)}h${two(Math.floor((sec % 3600) / 60))}m`;
}

export function count(n) {
  if (n < 10_000) return n.toLocaleString("en-US");
  const [v, unit] = n < 1e6 ? [n / 1000, "k"] : [n / 1e6, "M"];
  return `${v.toFixed(v < 100 ? 1 : 0).replace(/\.0$/, "")}${unit}`;
}

export const usd = (n) => `$${n.toFixed(n < 0.1 ? 4 : 2)}`;
export const percent = (part, whole) => `${Math.round((part / whole) * 100)}%`;
export const clock = (ms, seconds = true) => new Date(ms).toLocaleTimeString("zh-CN", { hour12: false, hour: "2-digit", minute: "2-digit", ...(seconds ? { second: "2-digit" } : {}) });

/** 今天只写时刻，别的日子带上日期。 */
export function when(ms, now = Date.now()) {
  const day = (t) => new Date(t).toDateString();
  return day(ms) === day(now) ? clock(ms, false) : `${new Date(ms).getMonth() + 1}月${new Date(ms).getDate()}日 ${clock(ms, false)}`;
}

/** 正文里的 Markdown 记号，一行摘要里只是噪音。 */
export const plain = (text) => String(text ?? "").slice(0, 600).replace(/\*\*|`|^#+ /gm, "");

/** 列表里的一行：只看开头，换行压成空格。整段几万字塞进一行，光排版就要卡一下。 */
export function line(text, max = 200) {
  const head = String(text ?? "").slice(0, max * 2).replace(/\s+/g, " ").trim();
  return head.length > max ? `${head.slice(0, max)}…` : head;
}
