// 下半部：一轮一段，点开看每一步。每行一样高，只画看得见的那些：几千步也不卡。

import { h, icon } from "./dom.js";
import { sumOf, GROUPS } from "./overview.js";
import { STATUS, brief, called, isBad, toolIcon } from "./tools.js";
import { count, dur, line, plain, usd, when } from "./format.js";

/** 一行多高，和 style.css 的 .row 一致。 */
const ROW = 28;
/** 几行一块：滚到附近才画，滚远了撤掉。 */
const BLOCK = 40;
const NEAR = 500;

const NAME = {
  user: "你插话", agent: "子代理来信", think: "思考", say: "回复", system: "系统提示", inject: "提醒", lead: "开头的背景", compact: "压缩上下文",
  note: "笔记", subagent: "子代理", workflow: "工作流", changes: "改了文件", ask: "提问", permit: "等批准", quiet: "没说话的请求",
};
export const nameOf = (rec) => (rec.kind === "tool" ? called(rec).name : rec.lead ? "背景" : NAME[rec.kind]);

/** 一行里名字后面写什么。 */
export function gist(rec) {
  const d = rec.data ?? {};
  switch (rec.kind) {
    case "tool":
      return rec.status === "writing" ? rec.draft : brief(rec);
    case "lead":
      return `${rec.recs.length} 条${rec.tokens ? ` · 约 ${count(rec.tokens)} token` : ""}`;
    case "system":
    case "inject":
      return `${rec.tokens ? `约 ${count(rec.tokens)} token · ` : ""}${plain(rec.text.replace(/<[^>]*>/g, "").trim())}`;
    case "compact":
      return d.beforeTokens ? `${count(d.beforeTokens)} → ${d.afterTokens ? count(d.afterTokens) : "…"}` : rec.text;
    case "subagent":
      return [d.role, rec.text, { running: "在跑", failed: "失败" }[d.status], d.toolCalls ? `${d.toolCalls} 次工具` : ""].filter(Boolean).join(" · ");
    case "workflow":
      return [d.title || rec.text, d.currentPhase].filter(Boolean).join(" · ");
    case "changes":
      return `${d.files?.length ?? 0} 个 · +${d.added ?? 0} −${d.removed ?? 0} · ${(d.files ?? []).map((f) => f.path).join("、")}`;
    case "quiet":
      return `输入 ${count(rec.use.input)} · 输出 ${count(rec.use.output)}`;
    default:
      return plain(rec.text);
  }
}

export function turnList(root, { onToggle, onSelect }) {
  /** 轮 → 它的一段：`{ el, head, body, blocks, sig }`。 */
  const parts = new Map();
  let blocks = []; // 所有展开着的块，从上到下
  let paint = null; // 画一行要用的：现在几点、选中了谁、在搜什么

  /** `only`：只有这几轮变了；不给就全看一遍。 */
  function draw(traj, now, view, only) {
    paint = { traj, now, view, longest: Math.max(1, ...traj.turns.map((t) => sumOf(traj, t, now).ms)) };
    const shown = traj.turns.filter(view.shows);
    const keep = new Set(shown);
    for (const [turn, part] of parts) if (!keep.has(turn)) (part.el.remove(), parts.delete(turn));
    let prev = null;
    for (const turn of shown) {
      const fresh = !parts.has(turn);
      const part = parts.get(turn) ?? create(turn);
      if (prev ? prev.nextSibling !== part.el : root.firstChild !== part.el) prev ? prev.after(part.el) : root.prepend(part.el);
      prev = part.el;
      if (fresh || !only || only.has(turn)) drawTurn(part);
    }
    blocks = shown.flatMap((turn) => parts.get(turn).blocks);
    fillNear();
  }

  function create(turn) {
    const head = h("button.head", { type: "button", onclick: () => onToggle(turn) });
    const body = h("div.rows");
    const part = { turn, el: h("section.turn", { "data-turn": turn.id }, head, body), head, body, blocks: [], sig: "" };
    parts.set(turn, part);
    return part;
  }

  function drawTurn(part) {
    const { turn } = part;
    const { traj, now, view, longest } = paint;
    const open = view.isOpen(turn);
    const sum = sumOf(traj, turn, now);
    const tools = turn.recs.filter((r) => r.kind === "tool");
    const bad = tools.filter(isBad).length;
    const cost = traj.look(turn).uses.reduce((n, u) => n + (u.usd || 0), 0);
    const running = turn.end == null;
    const sig = [turn.rev, open, longest, running && Math.floor(now / 1000), traj.look(turn).uses.length].join();
    if (sig !== part.sig) {
      part.sig = sig;
      part.el.classList.toggle("open", open);
      part.el.classList.toggle("running", running);
      part.head.setAttribute("aria-expanded", open);
      const from = turn.title?.kind === "agent" ? "子代理来信：" : "";
      const meta = [`第 ${turn.n} 轮`, when(turn.start), `${turn.steps.length} 步`, tools.length && `${tools.length} 个工具`, cost && usd(cost)].filter(Boolean).join(" · ");
      part.head.replaceChildren(
        icon("down", "icon.chevron"),
        h("span.title", null, from + (line(plain(turn.title?.text), open ? 600 : 160) || "没有新消息，自己接着跑的")),
        h("span.ms", null, running ? h("i.pulse") : null, dur(sum.ms)),
        h("span.meta", { title: turn.error || null }, meta, bad > 0 && h("em", null, ` · ${bad} 个失败`), turn.status === "cancelled" && " · 被停下了", turn.status === "failed" && h("em", null, ` · ${turn.error || "出错停下了"}`)),
        h("span.share", { "aria-hidden": "true" }, h("span", { style: `width:${Math.max(4, (sum.ms / longest) * 100)}%` }, GROUPS.filter(([g]) => sum.shares[g] > 0).map(([g]) => h(`i.${g}`, { style: `flex-grow:${sum.shares[g]}` })))),
      );
    }
    // 展开的才有行；高度先占好，滚到了再画。
    const rows = open ? view.rows(turn) : [];
    const n = Math.ceil(rows.length / BLOCK);
    while (part.blocks.length > n) part.blocks.pop().el.remove();
    while (part.blocks.length < n) {
      const block = { el: h("div"), rows: [], part, full: false };
      part.blocks.push(block);
      part.body.append(block.el);
    }
    part.blocks.forEach((block, i) => {
      block.rows = rows.slice(i * BLOCK, (i + 1) * BLOCK);
      block.el.style.height = `${block.rows.length * ROW}px`;
    });
    // 在跑的那一轮越来越长：尺子一截一截地放大，别每秒都把所有的条挪一遍。
    part.ruler = running ? 10_000 * 1.5 ** Math.max(0, Math.ceil(Math.log(sum.axis.len / 10_000) / Math.log(1.5))) : sum.axis.len;
  }

  function fillNear() {
    const top = root.scrollTop - NEAR;
    const bottom = root.scrollTop + root.clientHeight + NEAR;
    const near = blocks.map(({ el }) => el.offsetTop < bottom && el.offsetTop + el.offsetHeight > top);
    blocks.forEach((block, i) => {
      if (near[i]) fill(block);
      else if (block.full) block.el.replaceChildren();
      block.full = near[i];
    });
  }
  root.addEventListener("scroll", fillNear, { passive: true });

  function fill({ el, rows, part }) {
    rows.forEach((rec, i) => {
      const next = rowOf(rec, part);
      const had = el.children[i];
      if (had?.sig === next.sig) return;
      const row = next.build();
      row.sig = next.sig;
      if (had) had.replaceWith(row);
      else el.append(row);
    });
    while (el.children.length > rows.length) el.lastChild.remove();
  }

  /** 一行：先算出它长什么样（sig），和画着的一样就不动它。 */
  function rowOf(rec, part) {
    const { traj, now, view } = paint;
    const { axis } = sumOf(traj, rec.turn, now);
    const spans = traj.look(rec.turn).by.get(rec.id) ?? [];
    const at = (t) => (axis.at(t) / part.ruler) * 100;
    const bars = spans.map((s) => [s.cat, at(s.from).toFixed(2), (at(s.to ?? now) - at(s.from)).toFixed(2)]);
    const sum = (yours) => spans.reduce((n, s) => n + ((s.cat === "you") === yours ? (s.to ?? now) - s.from : 0), 0);
    const own = sum(false);
    const waited = sum(true);
    const status = rec.kind === "tool" && rec.status !== "running" ? STATUS[rec.status] : null;
    const note = waited > 1000 ? `等你 ${dur(waited)}` : null;
    const ran = spans.some((s) => s.cat !== "you") ? own : null;
    const running = rec.end == null && spans.some((s) => s.to == null);
    const first = rec.step?.recs[0] === rec;
    const chosen = view.selected?.id === rec.id;
    return {
      sig: [rec.id, rec.rev, chosen, view.query, first, running, dur(ran), status, note, bars].join("|"),
      build: () =>
        h(
          `div.row.${rec.kind}${isBad(rec) ? ".bad" : ""}${chosen ? ".on" : ""}${running ? ".running" : ""}`,
          { "data-id": rec.id, onclick: () => onSelect(rec) },
          h("span.no", null, first ? rec.step.n : ""),
          icon(isBad(rec) ? "warn" : rec.kind === "tool" ? toolIcon(rec) : rec.kind),
          h("span.txt", null, h("b", null, nameOf(rec)), marked(line(gist(rec)), view.query)),
          h("span.note", null, note, status && h("em", null, status)),
          h("span.lane", null, bars.map(([cat, left, width]) => h(`i.${cat}`, { style: `left:${left}%;width:${width}%` }))),
          h("span.ms", null, ran == null ? "" : dur(ran)),
        ),
    };
  }

  /** 把某一行滚到看得见的地方。 */
  function reveal(rec) {
    const part = parts.get(rec.turn);
    if (!part) return;
    let top = part.el.offsetTop;
    const rows = part.blocks.flatMap((b) => b.rows);
    const i = rows.indexOf(rec);
    const head = part.head.offsetHeight;
    if (i >= 0) top += head + i * ROW;
    const slack = i >= 0 ? head : 0; // 轮的标题会吸在顶上
    if (top - slack < root.scrollTop) root.scrollTop = top - slack - ROW;
    else if (top + ROW * 2 > root.scrollTop + root.clientHeight) root.scrollTop = top - root.clientHeight * 0.4;
  }

  /** 从上到下的所有行：上下键用。 */
  const visible = () => blocks.flatMap((b) => b.rows);

  return { draw, reveal, visible };
}

function marked(text, query) {
  const i = query ? text.toLowerCase().indexOf(query) : -1;
  return i < 0 ? text : h("span", null, text.slice(0, i), h("mark", null, text.slice(i, i + query.length)), text.slice(i + query.length));
}
