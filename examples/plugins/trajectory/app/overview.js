// 上半部：几个数、时间都去哪了、时间线、每次请求的上下文。

import { h, svg } from "./dom.js";
import { axisOf } from "./axis.js";
import { groupOf, shares } from "./model.js";
import { called, isBad } from "./tools.js";
import { clock, count, dur, line, percent, usd } from "./format.js";
import { hideTip, showTip } from "./tip.js";

/** mixed 是重开的老会话：只记了每一步从哪到哪，分不出模型和工具各花了多少。 */
export const GROUPS = [["model", "模型"], ["tool", "工具"], ["you", "等你"], ["mixed", "模型 + 工具"]];
export const CAT = { wait: "等第一个字", think: "在想", say: "在写回复", tool: "工具在跑", you: "等你", mixed: "模型和工具" };

const LABELS = 38; // 左边写字的那一列
const LANE = 12;
const LANE_GAP = 5;
const HEIGHT = 66;
const PLOT = 3 * LANE + 2 * LANE_GAP;
/** 点和拖的分界（像素）。 */
const DRAG = 4;

/** 一轮算好的数：跑完的只算一次。 */
export function sumOf(traj, turn, now) {
  const look = traj.look(turn);
  if (look.sum && turn.end != null) return look.sum;
  look.sum = { shares: shares(turn, look, now), axis: axisOf(turn, look, now), ms: (turn.end ?? now) - turn.start };
  return look.sum;
}

function totals(traj, now) {
  const t = { ms: 0, steps: 0, tools: 0, input: 0, cached: 0, output: 0, usd: 0, shares: { model: 0, tool: 0, you: 0, mixed: 0 } };
  for (const turn of traj.turns) {
    const sum = sumOf(traj, turn, now);
    t.ms += sum.ms;
    t.steps += turn.steps.length + traj.look(turn).quiet.length;
    t.tools += turn.recs.filter((r) => r.kind === "tool").length;
    for (const g in t.shares) t.shares[g] += sum.shares[g];
  }
  for (const u of traj.uses) for (const k of ["input", "cached", "output", "usd"]) t[k] += u[k] || 0;
  return t;
}

export function overview(root, { onPick, onRange, onChart }) {
  const stats = h("div.stats");
  const split = h("div.split");
  const legend = h("div.legend");
  const chart = svg("svg.chart", { height: HEIGHT, role: "img" });
  const tabs = h("div.tabs", { role: "tablist" }, ["time", "context"].map((id) => h("button", { type: "button", role: "tab", "data-chart": id, onclick: () => onChart(id) }, id === "time" ? "时间" : "上下文")));
  root.append(stats, split, h("div.legend-row", null, legend, tabs), chart);
  let hit = (_x, _y) => null; // 鼠标在哪一段上：画的时候给

  function draw(traj, now, view) {
    const t = totals(traj, now);
    drawStats(t, traj);
    drawSplit(t, view.chart, traj);
    for (const b of tabs.children) b.setAttribute("aria-selected", b.dataset.chart === view.chart);
    const width = chart.clientWidth;
    if (!width) return;
    chart.setAttribute("viewBox", `0 0 ${width} ${HEIGHT}`);
    hit = view.chart === "time" ? drawTime(traj, now, view, width) : drawContext(traj, view, width);
  }

  function drawStats(t, traj) {
    const known = traj.uses.length;
    const cells = [
      [dur(t.ms), "用时"],
      [count(t.steps), "问模型"],
      [count(t.tools), "工具"],
      known && [count(t.input), t.cached ? `输入 · 命中 ${percent(t.cached, t.input)}` : "输入"],
      known && [count(t.output), "输出"],
      t.usd > 0 && [usd(t.usd), "花费"],
    ].filter(Boolean);
    stats.title = known && known < t.steps ? `用量从装上这颗插件之后才开始记：${t.steps} 次请求里记到 ${known} 次` : "";
    stats.replaceChildren(...cells.map(([value, label]) => h("div", null, h("b", null, value), h("span", null, label))));
  }

  function drawSplit(t, which, traj) {
    const all = Object.values(t.shares).reduce((a, b) => a + b, 0) || 1;
    const parts = GROUPS.filter(([g]) => t.shares[g] > 0);
    split.replaceChildren(...parts.map(([g]) => h(`i.${g}`, { style: `flex-grow:${t.shares[g] / all}` })));
    legend.title = t.shares.mixed ? "重开的会话只记了每一步从哪到哪，分不出模型和工具各花了多少" : "";
    const key = (cls, name, value, share) => h("span", null, h(`i.${cls}`), name, h("b", null, value), share && h("b.share", null, share));
    if (which === "time") return legend.replaceChildren(...parts.map(([g, name]) => key(g, name, dur(t.shares[g]), percent(t.shares[g], all))));
    if (traj.uses.length) legend.replaceChildren(key("fresh", "新的输入", count(t.input - t.cached)), key("cached", "命中缓存", count(t.cached)));
    else legend.replaceChildren(h("span", null, "装上这颗插件之后的请求才有用量"));
  }

  // ---- 时间线：轮与轮之间的空闲压成一条缝 ----
  function drawTime(traj, now, view, width) {
    const turns = traj.turns;
    const room = width - LABELS;
    const gap = turns.length > 1 ? Math.min(8, (room * 0.2) / (turns.length - 1)) : 0;
    const sums = turns.map((turn) => sumOf(traj, turn, now));
    const k = (room - gap * (turns.length - 1)) / (sums.reduce((n, s) => n + s.axis.len, 0) || 1);
    let x = LABELS;
    const cols = turns.map((turn, i) => {
      const col = { turn, axis: sums[i].axis, x, w: sums[i].axis.len * k };
      x += col.w + gap;
      return col;
    });
    const xOf = (col, t) => col.x + col.axis.at(t) * k;
    const rects = {};
    const put = (cls, x0, x1, y, height) => {
      const list = (rects[cls] ??= []);
      const last = list.at(-1);
      // 挨着的并成一条：几千段挤在几百像素里，画出来是一样的。
      if (last && last.y === y && x0 - last.x1 < 0.6) last.x1 = Math.max(last.x1, x1);
      else list.push({ x0, x1: Math.max(x1, x0 + 1), y, height });
    };
    const yOf = (lane) => lane * (LANE + LANE_GAP);
    for (const col of cols) {
      for (let lane = 0; lane < 3; lane++) put("track", col.x, col.x + col.w, yOf(lane), LANE);
      for (const s of traj.look(col.turn).spans) {
        const lane = GROUPS.findIndex(([g]) => g === groupOf(s.cat));
        const at = [xOf(col, s.from), xOf(col, s.to ?? now)];
        if (s.cat === "mixed") put("mixed", ...at, 0, 2 * LANE + LANE_GAP);
        else put(s.cat, ...at, yOf(lane), LANE);
      }
    }
    // 失败的画在工具条的上沿：密了就连成虚线，不糊成一团。
    for (const col of cols) for (const r of col.turn.recs) if (isBad(r)) put("fail", Math.max(col.x, xOf(col, r.end) - 4), xOf(col, r.end), yOf(1) - 4, 3);
    const labels = [];
    let free = LABELS;
    for (const col of cols) {
      if (col.x < free || col.x + 7 * String(col.turn.n).length > width) continue;
      labels.push(svg("text.tick", { x: col.x, y: HEIGHT - 4 }, String(col.turn.n)));
      free = col.x + 12 + 7 * String(col.turn.n).length;
    }
    const range = view.range?.map((t) => {
      const col = cols.findLast((c) => c.turn.start <= t) ?? cols[0];
      return col ? xOf(col, t) : 0;
    });
    const chosen = view.selected && cols.find((c) => c.turn === view.selected.turn);
    chart.replaceChildren(
      ...["模型", "工具", "等你"].map((name, i) => svg("text.lane", { x: 0, y: yOf(i) + LANE - 2 }, name)),
      svg("text.lane", { x: 0, y: HEIGHT - 4 }, "第几轮"),
      ...["track", "mixed", "wait", "think", "say", "tool", "you", "fail"].filter((c) => rects[c]).map((c) => svg(`path.${c}`, { d: rects[c].map(rectPath).join("") })),
      ...labels,
      ...(range ? [svg("rect.veil", { x: LABELS, y: -2, width: Math.max(0, range[0] - LABELS), height: PLOT + 4 }), svg("rect.veil", { x: range[1], y: -2, width: Math.max(0, width - range[1]), height: PLOT + 4 })] : []),
      ...(chosen ? [svg("path.caret", { d: `M${xOf(chosen, view.selected.at)} -3v${PLOT + 6}` })] : []),
    );
    return (px, py) => {
      const col = cols.findLast((c) => px >= c.x - gap / 2);
      if (!col) return null;
      const t = col.axis.time(Math.min(Math.max(0, px - col.x), col.w) / k);
      const lane = GROUPS[Math.min(2, Math.max(0, Math.floor((py + LANE_GAP / 2) / (LANE + LANE_GAP))))][0];
      const reach = 3 / k; // 三个像素以内都算指着它
      const near = traj.look(col.turn).spans.filter((s) => (groupOf(s.cat) === lane || s.cat === "mixed") && s.from - reach <= t && (s.to ?? now) + reach >= t);
      const span = near.sort((a, b) => dist(a, t, now) - dist(b, t, now))[0];
      const name = span?.rec?.kind === "tool" && span.cat === "tool" ? called(span.rec).name : span && CAT[span.cat];
      return {
        time: t,
        pick: span?.rec ?? col.turn,
        tip: span
          ? [`${name} ${dur((span.to ?? now) - span.from)}`, `第 ${col.turn.n} 轮 · ${clock(span.from)}`]
          : [`第 ${col.turn.n} 轮 ${dur((col.turn.end ?? now) - col.turn.start)}`, line(col.turn.title?.text, 40), clock(col.turn.start)],
      };
    };
  }

  // ---- 每次请求发了多少：灰的是缓存里有的，蓝的是新付的 ----
  function drawContext(traj, view, width) {
    const uses = traj.uses;
    if (!uses.length) {
      chart.replaceChildren();
      return () => null;
    }
    const max = Math.max(...uses.map((u) => u.input));
    const step = niceStep(max);
    const w = (width - LABELS) / uses.length;
    const bar = Math.min(24, Math.max(0.8, w - Math.min(2, w * 0.3)));
    const y = (n) => PLOT - (n / max) * (PLOT - 4);
    const xOf = (i) => LABELS + i * w;
    const box = (i, from, to) => rectPath({ x0: xOf(i), x1: xOf(i) + bar, y: y(to), height: Math.max(0.5, y(from) - y(to)) });
    const missed = new Set(traj.misses().map((m) => m.use));
    const ticks = [step, step * 2].filter((n) => n <= max);
    const chosen = uses.indexOf(view.selected?.step?.use ?? view.selected?.use);
    chart.replaceChildren(
      ...ticks.flatMap((n) => [svg("path.grid", { d: `M${LABELS} ${y(n)}H${width}` }), svg("text.lane", { x: 0, y: y(n) + 4 }, n < 1000 ? String(n) : n < 1e6 ? `${n / 1000}k` : `${n / 1e6}M`)]),
      svg("path.cached", { d: uses.map((u, i) => box(i, 0, u.cached)).join("") }),
      svg("path.fresh", { d: uses.map((u, i) => box(i, u.cached, u.input)).join("") }),
      ...uses.flatMap((u, i) => (missed.has(u) ? [svg("circle.fail", { cx: xOf(i) + bar / 2, cy: Math.max(3, y(u.input) - 4), r: 2.5 })] : [])),
      svg("text.lane", { x: 0, y: HEIGHT - 4 }, "第几次"),
      svg("text.tick", { x: LABELS, y: HEIGHT - 4 }, "1"),
      svg("text.tick.end", { x: width, y: HEIGHT - 4 }, String(uses.length)),
      ...(chosen >= 0 ? [svg("path.caret", { d: `M${xOf(chosen) + bar / 2} -3v${PLOT + 6}` })] : []),
    );
    return (px) => {
      const i = Math.min(uses.length - 1, Math.max(0, Math.floor((px - LABELS) / w)));
      const u = uses[i];
      return {
        pick: owner(traj, u),
        tip: [`第 ${i + 1} 次 · ${count(u.input)}`, `命中缓存 ${count(u.cached)}（${percent(u.cached, u.input)}）`, `输出 ${count(u.output)}${u.usd ? ` · ${usd(u.usd)}` : ""}`, missed.has(u) && "缓存断了：上次发过的开头没命中"],
      };
    };
  }

  // ---- 指、点、拖 ----
  const where = (e) => {
    const box = chart.getBoundingClientRect();
    return hit(e.clientX - box.left, e.clientY - box.top);
  };
  let drag = null;
  chart.addEventListener("pointerdown", (e) => {
    drag = { x: e.clientX, from: where(e)?.time };
    chart.setPointerCapture(e.pointerId);
  });
  chart.addEventListener("pointermove", (e) => {
    const at = where(e);
    if (drag?.from != null && at && Math.abs(e.clientX - drag.x) > DRAG) {
      hideTip();
      return onRange([Math.min(drag.from, at.time), Math.max(drag.from, at.time)]);
    }
    if (at) showTip(e, ...at.tip);
    else hideTip();
  });
  chart.addEventListener("pointerup", (e) => {
    const clicked = drag && Math.abs(e.clientX - drag.x) <= DRAG;
    drag = null;
    const at = clicked && where(e);
    if (at?.pick) onPick(at.pick);
  });
  chart.addEventListener("pointerleave", hideTip);

  return { draw, chart };
}

const dist = (s, t, now) => Math.max(s.from - t, t - (s.to ?? now), 0);

/** 这次请求是哪一步的：点上下文图的一根就跳过去。 */
export function owner(traj, use) {
  for (const turn of traj.turns) {
    const step = turn.steps.find((s) => traj.look(turn) && s.use === use);
    if (step) return step.recs[0];
    const quiet = traj.look(turn).quiet.find((r) => r.use === use);
    if (quiet) return quiet;
  }
  return null;
}

/** 1 / 2 / 5 × 10ⁿ：最多两条线。 */
function niceStep(max) {
  const base = 10 ** Math.floor(Math.log10(max));
  return [0.2, 0.5, 1, 2, 5].map((k) => k * base).find((s) => max / s < 3);
}

function rectPath({ x0, x1, y, height }) {
  const w = x1 - x0;
  const r = Math.min(2, w / 2, height / 2);
  if (r < 1) return `M${x0} ${y}h${w}v${height}h${-w}z`;
  return `M${x0 + r} ${y}h${w - 2 * r}a${r} ${r} 0 0 1 ${r} ${r}v${height - 2 * r}a${r} ${r} 0 0 1 ${-r} ${r}h${2 * r - w}a${r} ${r} 0 0 1 ${-r} ${-r}v${2 * r - height}a${r} ${r} 0 0 1 ${r} ${-r}z`;
}
