// 时刻 → 画在哪。等你太久的那段压短：你去吃了个饭，不压的话别的条就全缩成一个点。

/** 等你的一段最多占这一轮干活时间的几成，但至少留 5 秒那么长。 */
const WAIT_SHARE = 0.25;
const WAIT_MIN = 5000;

/** 一轮的轴：`len` 总长，`at(时刻)` 在哪，`time(位置)` 反过来。 */
export function axisOf(turn, look, now) {
  const end = Math.max(turn.end ?? now, turn.start + 1);
  const waits = merge(look.spans.filter((s) => s.cat === "you").map((s) => [s.from, Math.min(s.to ?? now, end)]));
  const waited = waits.reduce((n, [a, b]) => n + b - a, 0);
  const cap = Math.max((end - turn.start - waited) * WAIT_SHARE, WAIT_MIN);
  // 一截一截：[从, 到, 画在, 每毫秒画多长]。
  const parts = [];
  let len = 0;
  const add = (from, to, shown) => {
    if (to > from) parts.push([from, to, len, shown / (to - from)]);
    len += Math.max(0, shown);
  };
  let at = turn.start;
  for (const [from, to] of waits.filter(([a, b]) => b - a > cap)) {
    add(at, from, from - at);
    add(from, to, cap);
    at = to;
  }
  add(at, end, end - at);
  return {
    len,
    at(t) {
      const [from, to, x, k] = parts.findLast((p) => t >= p[0]) ?? parts[0];
      return x + (Math.min(Math.max(t, from), to) - from) * k;
    },
    time(x) {
      const [from, , x0, k] = parts.findLast((p) => x >= p[2]) ?? parts[0];
      return from + (x - x0) / k;
    },
  };
}

function merge(list) {
  const out = [];
  for (const [a, b] of list.sort((x, y) => x[0] - y[0])) {
    const last = out.at(-1);
    if (last && a <= last[1]) last[1] = Math.max(last[1], b);
    else out.push([a, b]);
  }
  return out;
}
