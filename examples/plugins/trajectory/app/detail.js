// 点开一行：它的全部。

import { copyButton, h, icon } from "./dom.js";
import { gist, nameOf } from "./turns.js";
import { STATUS, called, isBad, toolIcon } from "./tools.js";
import { clock, count, dur, line, percent, usd } from "./format.js";

/** 一段文字先露多少，剩下的点「展开」。 */
const FOLD = 4000;

/** `onAsk` 回 null = 现在不能问（看的不是桌面端的当前会话）。 */
export function detail(root, { onClose, onMove, onSelect, onAsk }) {
  let shown = null; // 上次画的是谁：换了才回到顶上
  let drawn = ""; // 画的时候长什么样：没变就不动，不然正在选的字会丢

  function draw(traj, rec, now) {
    root.hidden = !rec;
    if (!rec) return void (shown = drawn = null);
    const spans = traj.look(rec.turn).by.get(rec.id) ?? [];
    const use = rec.step?.use ?? rec.use;
    const sig = [rec.id, rec.rev, use?.at, ...spans.map((s) => [s.cat, s.from, s.to ?? now])].join();
    if (sig === drawn) return;
    drawn = sig;
    const top = shown === rec.id ? root.querySelector(".body")?.scrollTop : 0;
    const open = new Set(shown === rec.id ? [...root.querySelectorAll("[data-open]")].map((b) => b.dataset.open) : []);
    shown = rec.id;
    const { server } = rec.kind === "tool" ? called(rec) : {};
    const button = (name, label, run) => h("button.ghost", { type: "button", title: label, "aria-label": label, onclick: run }, icon(name));
    const status = rec.kind === "tool" ? (STATUS[rec.status] ?? "成功") : null;
    const where = `第 ${rec.turn.n} 轮${rec.step ? ` · 第 ${rec.step.n} 步` : ""}`;
    const body = h("div.body", null, facts(rec, spans, now), request(use, traj.misses().find((m) => m.use === use)), content(rec, open, onSelect));
    root.replaceChildren(
      h(
        "header",
        null,
        icon(isBad(rec) ? "warn" : rec.kind === "tool" ? toolIcon(rec) : rec.kind),
        h("b", null, nameOf(rec)),
        server && h("span.sub", null, server),
        status && h(`span.status${isBad(rec) ? ".bad" : ""}`, null, status),
        h("span.sub.where", null, where),
        askButton(onAsk(() => `${where}，${nameOf(rec)}${status ? `（${status}）` : ""}：${line(gist(rec))}`)),
        button("up", "上一行（↑）", () => onMove(-1)),
        button("down", "下一行（↓）", () => onMove(1)),
        button("close", "关上（Esc）", onClose),
      ),
      body,
    );
    body.scrollTop = top ?? 0;
  }

  return { draw };
}

function askButton(ask) {
  if (!ask) return null;
  const button = h("button.chip", { type: "button", title: "让这个会话的 AI 说说这一步" }, "问 AI");
  button.onclick = async () => {
    button.disabled = true;
    button.textContent = await ask().then(() => "问了，看对话", (e) => e.message);
  };
  return button;
}

const grid = (pairs) => h("dl", null, ...pairs.filter(Boolean).flatMap(([k, v]) => [h("dt", null, k), h("dd", null, v)]));

/** 一排小数字，和总览里的一个样。 */
const tiles = (pairs) => h("div.stats.small", null, ...pairs.filter(Boolean).map(([value, label]) => h("div", null, h("b", null, value), h("span", null, label))));

/** 花了多久，分别在干嘛。 */
function facts(rec, spans, now) {
  if (rec.kind === "lead") return null;
  const time = (cat, label) => {
    const ms = spans.filter((s) => s.cat === cat).reduce((n, s) => n + (s.to ?? now) - s.from, 0);
    return ms > 0 && [dur(ms), label];
  };
  const said = rec.waits.at(-1)?.decision;
  return [
    tiles([
      time("tool", "跑了"),
      time("you", said ? `等你 · ${said}` : "等你"),
      time("wait", "等第一个字"),
      time("think", rec.kind === "tool" ? "模型先想了" : "在想"),
      time("say", "在写"),
      time("mixed", "这一步一共"),
      [clock(rec.at), "开始"],
      rec.tokens != null && [`≈${count(rec.tokens)}`, "token"],
      rec.images > 0 && [rec.images, "张图"],
    ]),
    rec.approval && h("p.prose", null, `自动放行：${rec.approval}`),
  ];
}

/** 这一步的那次请求：发了多少，几成是缓存里有的。`miss` = 缓存断在这里。 */
function request(use, miss) {
  if (!use) return null;
  return h(
    "section",
    null,
    h("h3", null, "这次请求", h("span", null, use.model)),
    h("div.split", null, h("i.cached", { style: `flex-grow:${use.cached}` }), h("i.fresh", { style: `flex-grow:${use.input - use.cached}` })),
    tiles([
      [count(use.input), `输入 · 命中 ${percent(use.cached, use.input)}`],
      [count(use.output), use.thinking > 0 ? `输出 · 思考 ${count(use.thinking)}` : "输出"],
      [dur(use.ms), "用时"],
      use.ms > 0 && use.output > 0 && [Math.round((use.output * 1000) / use.ms), "token/秒"],
      use.usd > 0 && [usd(use.usd), "花费"],
    ]),
    miss && h("p.prose", null, `缓存断了：上一次发过 ${count(miss.prev.input)}，这次只命中 ${count(use.cached)}，其余要重新付钱。两次隔了 ${dur(use.from - miss.prev.at)}。`),
  );
}

/** 一段等宽文字：能复制，太长先折起来。 */
function block(title, text, open, cls = "") {
  const full = String(text ?? "");
  const pre = h(`pre${cls}`);
  const more = h("button.more", { type: "button" });
  const paint = (all) => {
    pre.textContent = all ? full : full.slice(0, FOLD);
    more.hidden = full.length <= FOLD || all;
    more.textContent = `展开剩下的 ${count(full.length - FOLD)} 字`;
    if (all) more.dataset.open = title;
  };
  more.onclick = () => paint(true);
  paint(open.has(title));
  return h("section", null, h("h3", null, title, copyButton(() => full)), pre, more);
}

function content(rec, open, onSelect) {
  const d = rec.data ?? {};
  switch (rec.kind) {
    case "tool":
      return [...input(rec, open), output(rec, open)];
    case "lead":
      return h("div.list", null, rec.recs.map((r) => h("button", { type: "button", onclick: () => onSelect(r) }, icon(r.kind), h("b", null, nameOf(r)), h("span", null, gist(r)))));
    case "ask":
    case "permit":
      return [rec.text && h("p.prose", null, rec.text), questions(rec.questions), d.server && grid([["谁要的", d.server], ["说明", d.message], ["地址", d.url]].filter(([, v]) => v))];
    case "changes":
      return h("div.list", null, (d.files ?? []).map((f) => h("div", null, h("span.path", null, f.path), h("span.add", null, `+${f.added ?? 0}`), h("span.del", null, `−${f.removed ?? 0}`))));
    case "subagent":
      return [grid([["角色", d.role || d.subagentType || "—"], ["工具", `${d.toolCalls ?? 0} 次`], ["用时", dur(d.durationMs)]]), d.output && block("说了什么", d.output, open)];
    case "workflow":
      return [
        d.phases?.length && block("阶段", d.phases.map((p) => [p.title, p.detail].filter(Boolean).join(" · ")).join("\n"), open),
        d.agents?.length && block("子代理", d.agents.map((a) => [a.label || a.agentId, a.status, a.phase].filter(Boolean).join(" · ")).join("\n"), open),
        d.logs?.length && block("日志", d.logs.map((l) => (typeof l === "string" ? l : JSON.stringify(l))).join("\n"), open),
        (d.result || d.error) && block(d.error ? "出错" : "结果", d.error || d.result, open),
      ];
    case "compact":
      return grid([["压缩前", d.beforeTokens && count(d.beforeTokens)], ["压缩后", d.afterTokens && count(d.afterTokens)], ["为什么", { auto: "快满了，自动压的", manual: "手动压的" }[d.trigger] ?? d.trigger], ["出错", d.error]].filter(([, v]) => v));
    case "quiet":
      return h("p.prose", null, "这次请求没有给出文字，也没有叫工具。多半是收尾时让模型记一下账。");
    default: {
      const prose = rec.kind === "think" || rec.kind === "say" || rec.kind === "user" || rec.kind === "agent";
      return [block("全文", rec.text, open, prose ? ".prose" : ""), rec.truncated && h("p.prose", null, `太长，Dock 只留了开头，原文 ${count(rec.chars)} 字。`)];
    }
  }
}

/** 参数：常见的几颗画成看得懂的样子，其余一项一项列。 */
function input(rec, open) {
  if (rec.status === "writing") return [block("正在写参数", rec.draft, open)];
  const { name, args } = called(rec);
  if (args.command) return [block("命令", args.command, open)];
  if (name === "search_replace") return [h("section", null, h("h3", null, h("span.path", null, args.file_path)), diff(args.old_string ?? "", args.new_string ?? ""))];
  if (name === "write_file") return [block(args.file_path ?? "写入", args.content ?? "", open)];
  if (args.todos) return [h("section", null, h("h3", null, "清单"), h("div.list", null, args.todos.map((t) => h(`div.${t.status ?? "same"}`, null, h("span", null, t.content ?? `#${t.id}`), h("span.sub", null, TODO[t.status] ?? "改内容")))))];
  if (args.questions || rec.questions) return [questions(rec.questions ?? args.questions)];
  const entries = Object.entries(args);
  if (!entries.length) return [];
  return entries.every(([, v]) => String(v).length < 200 && typeof v !== "object")
    ? [h("section", null, h("h3", null, "参数"), grid(entries.map(([k, v]) => [k, String(v)])))]
    : entries.map(([k, v]) => block(k, typeof v === "string" ? v : JSON.stringify(v, null, 2), open));
}

const TODO = { completed: "做完", in_progress: "在做", pending: "没做", awaiting_user: "等你", cancelled: "不做了" };

function output(rec, open) {
  if (!rec.output) return rec.end == null ? h("p.prose", null, "还在跑，没有输出") : null;
  return block(rec.end == null ? "到目前为止的输出" : "结果", pretty(rec.output), open);
}

function pretty(text) {
  if (!/^\s*[[{]/.test(text)) return text;
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

/** 改前改后：头尾一样的行只当背景。 */
function diff(before, after) {
  const a = before.split("\n");
  const b = after.split("\n");
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head += 1;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a.at(-1 - tail) === b.at(-1 - tail)) tail += 1;
  const rows = (list, cls) => list.map((text) => h(`span${cls}`, null, text || " "));
  return h("pre.diff", null, rows(a.slice(0, head), ""), rows(a.slice(head, a.length - tail), ".del"), rows(b.slice(head, b.length - tail), ".add"), rows(tail ? a.slice(-tail) : [], ""));
}

const questions = (list = []) =>
  list.map((q, i) =>
    h("section", null, h("h3", null, list.length > 1 ? `第 ${i + 1} 题` : "题目"), h("p.prose", null, q.question), h("div.list", null, (q.options ?? []).map((o) => h("div", null, h("span", null, o.label ?? o), h("span.sub", null, o.description !== o.label ? o.description : ""))))),
  );
