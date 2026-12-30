// 会话轨迹：选会话、取历史、接实时，把上半部（overview）、列表（turns）、详情（detail）串起来。
// window.dock 是桌面端放进来的（docs/DOCK-APP.md）。会话事件来自 dock.call("threads.…")，
// 每次请求的用量来自插件脚本 dock.app.call("uses")。

import { h, icon } from "./dom.js";
import { Trajectory, rowsOf } from "./model.js";
import { overview, owner } from "./overview.js";
import { gist, nameOf, turnList } from "./turns.js";
import { detail } from "./detail.js";
import { called, isBad } from "./tools.js";
import { clock, dur, when } from "./format.js";

const $ = (id) => document.getElementById(id);
/** 实时推得很密：列表和总览各按自己的节奏重画。 */
const LIST_MS = 150;
const TOP_MS = 1000;
/** 收不到推送的会话多久重取一次。 */
const POLL_MS = 3000;

const saved = JSON.parse(localStorage.getItem("view") ?? "{}");
const remember = (change) => localStorage.setItem("view", JSON.stringify(Object.assign(saved, change)));

let traj = new Trajectory();
/** 看的是哪个会话；`follow` = 跟着桌面端当前会话走；`early` = 取历史期间推来的，先攒着。 */
const at = { id: null, follow: true, live: false, early: null, turn: 0, poll: 0 };

const view = {
  chart: saved.chart ?? "time",
  query: "",
  badOnly: false,
  range: null,
  selected: null,
  /** 手动开合过的轮；没动过的只开最后一轮。 */
  opened: new Map(),
  filtering: () => Boolean(view.query || view.badOnly || view.range),
  isOpen: (turn) => view.filtering() || (view.opened.get(turn.id) ?? turn === traj.turns.at(-1)),
  rows: (turn) => rowsOf(turn, traj.look(turn)).flatMap((r) => (view.filtering() && r.kind === "lead" ? r.recs : [r])).filter(matches),
  shows: (turn) => !view.filtering() || (view.query && matches(turn.title ?? {})) || view.rows(turn).length > 0,
};

function matches(rec) {
  if (view.badOnly && !isBad(rec)) return false;
  if (view.range && !(rec.at <= view.range[1] && (rec.end ?? Date.now()) >= view.range[0])) return false;
  if (!view.query) return true;
  // 搜的是全文，拼一次就留着：别每敲一个字都把几千条结果再拼一遍。
  if (rec.hayOf !== rec.rev) {
    rec.hayOf = rec.rev;
    rec.hay = [rec.kind && nameOf(rec), rec.kind && gist(rec), rec.text, rec.output, rec.args && JSON.stringify(rec.args), rec.data && JSON.stringify(rec.data)].filter(Boolean).join("\n").toLowerCase();
  }
  return rec.hay.includes(view.query);
}

// ---- 画 ----

const top = overview($("overview"), {
  onPick: (x) => (x.recs ? showTurn(x) : select(x)),
  onRange: (range) => {
    view.range = range;
    drawAll();
  },
  onChart: (chart) => {
    view.chart = chart;
    remember({ chart });
    drawTop();
  },
});
const list = turnList($("turns"), {
  onToggle(turn) {
    if (view.filtering()) return;
    view.opened.set(turn.id, !view.isOpen(turn));
    drawList();
  },
  onSelect: (rec) => select(rec === view.selected ? null : rec),
});
const pane = detail($("detail"), {
  onClose: () => select(null),
  onMove: move,
  onSelect: select,
  // 插件只能送进当前会话：看着别的会话时不给问，免得问错人。
  onAsk: (about) => (at.id === dock.activeThread ? () => dock.app.call("ask", { about: about() }) : null),
});

/** 列表停在底部就跟着新的走；往上翻了就不打扰。 */
let pinned = true;
const box = $("turns");
box.addEventListener("scroll", () => (pinned = box.scrollHeight - box.scrollTop - box.clientHeight < 40), { passive: true });

let listTimer = 0;
let topTimer = 0;
let topDrawn = 0; // 总览上次画完的时刻
function changed() {
  listTimer ||= setTimeout(() => drawList(traj.dirty), LIST_MS);
  topTimer ||= setTimeout(drawTop, Math.max(LIST_MS, TOP_MS - (Date.now() - topDrawn)));
}

function drawList(only) {
  clearTimeout(listTimer);
  listTimer = 0;
  const now = Date.now();
  const stick = pinned;
  list.draw(traj, now, view, only && !view.filtering() ? new Set(only) : null);
  if (stick) box.scrollTop = box.scrollHeight;
  if (!only || only.has(view.selected?.turn)) pane.draw(traj, view.selected, now);
  traj.dirty.clear();
  const none = !traj.turns.length ? (at.id ? "这个会话还没有记录" : "先选一个会话") : view.filtering() && !box.childElementCount ? "没有符合的" : "";
  $("empty").textContent = none;
  $("empty").hidden = !none;
}

function drawTop() {
  clearTimeout(topTimer);
  topTimer = 0;
  const now = (topDrawn = Date.now());
  top.draw(traj, now, view);
  drawFinds();
  const last = traj.turns.at(-1);
  const running = last && last.end == null;
  $("state").className = running ? "running" : "";
  $("state").textContent = running ? `在跑 ${dur(now - last.start)}` : elsewhere() ? "不在眼前，隔几秒看一次" : "";
}

function drawAll() {
  drawTop();
  drawList();
}

/** 值得看的几处：点一下跳过去。 */
function drawFinds() {
  const spans = traj.turns.flatMap((t) => traj.look(t).spans.filter((s) => s.to != null && s.rec));
  const longest = (cat) => spans.filter((s) => s.cat === cat).reduce((m, s) => (m && m.to - m.from >= s.to - s.from ? m : s), null);
  const slow = longest("tool");
  const wait = longest("you");
  const bad = traj.turns.flatMap((t) => t.recs.filter(isBad)).length;
  const misses = traj.misses();
  const chip = (text, title, onclick, on) => h("button.chip", { type: "button", title, onclick, "aria-pressed": on == null ? null : String(on) }, text);
  $("finds").replaceChildren(
    ...[
      view.range && chip(`${view.range.map((t) => clock(t, view.range[1] - view.range[0] < 120_000)).join("–")} ✕`, "只看这一段里的。点一下看全部", () => ((view.range = null), drawAll()), true),
      (bad > 0 || view.badOnly) && chip(`失败 ${bad}`, "只看失败的工具", () => ((view.badOnly = !view.badOnly), drawAll()), view.badOnly),
      slow && slow.to - slow.from > 1000 && chip(`最慢 ${called(slow.rec).name} ${dur(slow.to - slow.from)}`, "跳到最慢的那次工具", () => select(slow.rec)),
      misses.length > 0 && chip(`缓存断了 ${misses.length} 次`, "上一次发过的开头没命中缓存，要重新付钱。点一下挨个看", () => select(nextOf(misses.map((m) => owner(traj, m.use))))),
      wait && wait.to - wait.from > 10_000 && chip(`等你 ${dur(wait.to - wait.from)}`, "跳到等你最久的那次", () => select(wait.rec)),
    ].filter(Boolean),
  );
}

const nextOf = (recs) => recs[(recs.indexOf(view.selected) + 1) % recs.length];

function select(rec) {
  view.selected = rec;
  if (rec && !view.isOpen(rec.turn)) view.opened.set(rec.turn.id, true);
  if (rec) pinned = false;
  drawAll();
  // 详情占了地方，等它摆好再把那一行滚出来。
  if (rec) requestAnimationFrame(() => list.reveal(rec));
}

function showTurn(turn) {
  view.opened.set(turn.id, true);
  pinned = false;
  drawList();
  list.reveal({ turn });
}

function move(by) {
  const rows = list.visible();
  // 选中的可能是「开头的背景」里的一条：从那一行接着走。
  const i = rows.findIndex((r) => r === view.selected || r.recs?.includes(view.selected));
  const next = rows[i < 0 ? (by > 0 ? 0 : rows.length - 1) : i + by];
  if (next) select(next);
}

// ---- 数据 ----

const params = (e) => ({ ...e.payload, seq: e.seq, timestamp: e.timestamp });

async function open(id) {
  const turn = ++at.turn;
  clearTimeout(at.poll);
  Object.assign(at, { id, early: [] });
  Object.assign(view, { selected: null, range: null, opened: new Map() });
  pane.draw(traj, null);
  document.body.classList.add("loading");
  try {
    const [watch, history, uses] = await Promise.all([dock.call("threads.watch", { threadId: id }), dock.call("threads.history", { threadId: id }), dock.app.call("uses", { session: id })]);
    if (turn !== at.turn) return;
    const early = at.early;
    traj = new Trajectory();
    Object.assign(at, { live: Boolean(watch?.live), early: null });
    for (const e of history.events ?? []) traj.feed(e.method, params(e));
    for (const e of early) traj.feed(e.method, e.params);
    uses.forEach((row) => traj.addUse(row));
    pinned = true;
    drawAll();
    poll();
  } catch (e) {
    if (turn !== at.turn) return;
    traj = new Trajectory();
    at.early = null;
    drawAll();
    $("empty").textContent = `读不到这个会话：${e.message}`;
    $("empty").hidden = false;
  } finally {
    if (turn === at.turn) document.body.classList.remove("loading");
  }
}

/** 重取一遍，只喂没见过的。断线重连、没有推送的会话用。 */
async function refresh() {
  const { id, turn } = at;
  const [history, uses] = await Promise.all([dock.call("threads.history", { threadId: id }), dock.app.call("uses", { session: id })]);
  if (turn !== at.turn || at.early) return;
  if ((history.events ?? []).some((e) => traj.feed(e.method, params(e)) === "reload")) return open(id);
  uses.forEach((row) => traj.addUse(row));
  if (traj.dirty.size) changed();
}

/** 开着、但收不到它的推送：主窗口只推当前会话的。没开着的不会再变。 */
const elsewhere = () => !at.live && threads.find((t) => t.id === at.id)?.open;

/** 收不到推送就隔几秒重取；会话越长取得越慢，间隔跟着放长。藏起来的时候不取。 */
function poll(cost = 0) {
  clearTimeout(at.poll);
  if (!elsewhere()) return;
  at.poll = setTimeout(async () => {
    const from = performance.now();
    if (!document.hidden) await refresh().catch(() => {});
    poll(performance.now() - from);
  }, Math.max(POLL_MS, cost * 10));
}

dock.on("event", (e) => {
  if (e.threadId !== at.id) return;
  if (at.early) return void at.early.push(e);
  const got = traj.feed(e.method, e.params);
  if (got === "reload") return open(at.id);
  if (got === "new") changed();
});
dock.app.on("use", ({ session, row }) => {
  if (session !== at.id || at.early) return;
  traj.addUse(row);
  changed();
});

// ---- 选会话 ----

let threads = [];
const named = (t) => t.title || "没有标题";
const project = (t) => (t.chat ? "聊天" : (t.cwd ?? "").split("/").filter(Boolean).at(-1));

async function loadThreads() {
  const all = (await dock.call("threads.list")).threads ?? [];
  // 开着的在前，其余按最近。开着但没说过话的空白页不列。
  threads = all.filter((t) => t.id === dock.activeThread || (t.open ? t.title !== "当前会话" : t.updatedAt > 0)).sort((a, b) => Number(b.open ?? false) - Number(a.open ?? false) || b.updatedAt - a.updatedAt);
  drawPicked();
}

function drawPicked() {
  const t = threads.find((x) => x.id === at.id);
  $("title").textContent = t ? named(t) : "会话轨迹";
  $("subtitle").textContent = [t && project(t), at.follow ? "跟着当前会话" : t && (t.open ? "开着" : when(t.updatedAt))].filter(Boolean).join(" · ");
}

const menu = $("menu");
const [find] = menu.getElementsByTagName("input");
function drawMenu() {
  const query = find.value.trim().toLowerCase();
  const option = (title, sub, on, run) => h("button", { type: "button", role: "option", "aria-selected": String(on), onclick: () => (menu.hidePopover(), run()) }, h("b", null, title), h("span", null, sub), on ? icon("check") : null);
  menu.querySelector("[role=listbox]").replaceChildren(
    ...[
      dock.activeThread && !query && option("跟着当前会话", "切到哪个就看哪个", at.follow, () => show(dock.activeThread, true)),
      ...threads.filter((t) => `${named(t)} ${t.cwd}`.toLowerCase().includes(query)).slice(0, 200).map((t) => option(named(t), [project(t), t.open ? "开着" : when(t.updatedAt)].filter(Boolean).join(" · "), !at.follow && t.id === at.id, () => show(t.id, false))),
    ].filter(Boolean),
  );
}
menu.addEventListener("toggle", async (e) => {
  if (e.newState !== "open") return;
  find.value = "";
  drawMenu();
  find.focus();
  await loadThreads().catch(() => {});
  drawMenu();
});
find.addEventListener("input", drawMenu);

async function show(id, follow) {
  at.follow = follow;
  const opening = id === at.id ? null : open(id);
  drawPicked();
  // 新开的会话不在上次取的列表里。
  if (!threads.some((t) => t.id === id)) await loadThreads().catch(() => {});
  await opening;
}
dock.on("activeThread", (id) => at.follow && id && id !== at.id && show(id, true));

// ---- 按钮和键盘 ----

const [search] = $("search").getElementsByTagName("input");
$("search").prepend(icon("search"));
$("pick").append(icon("down", "icon.chevron"));
let typing = 0;
search.addEventListener("input", () => {
  clearTimeout(typing);
  typing = setTimeout(() => {
    view.query = search.value.trim().toLowerCase();
    drawList();
  }, 120);
});

function drawButtons() {
  const set = (id, name, label) => {
    $(id).replaceChildren(icon(name));
    $(id).title = label;
    $(id).setAttribute("aria-label", label);
  };
  set("shrink", saved.small ? "down" : "up", saved.small ? "展开总览" : "收起总览");
  document.body.classList.toggle("small", Boolean(saved.small));
  const all = traj.turns.length > 0 && traj.turns.every(view.isOpen);
  set("fold", all ? "fold" : "unfold", all ? "全部收起" : "全部展开");
}
$("shrink").onclick = () => {
  remember({ small: !saved.small });
  drawButtons();
  drawTop();
};
$("fold").onclick = () => {
  const all = traj.turns.every(view.isOpen);
  for (const turn of traj.turns) view.opened.set(turn.id, !all);
  drawButtons();
  drawList();
};

addEventListener("keydown", (e) => {
  const typingNow = e.target instanceof HTMLInputElement;
  if (e.key === "Escape" && !menu.matches(":popover-open")) {
    if (typingNow && search.value) {
      search.value = view.query = "";
      drawList();
    } else if (view.selected) select(null);
    else if (view.filtering()) {
      Object.assign(view, { range: null, badOnly: false });
      drawAll();
    }
  }
  if (typingNow || e.metaKey || e.ctrlKey) return;
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    move(e.key === "ArrowDown" ? 1 : -1);
  }
  if (e.key === "/") {
    e.preventDefault();
    search.focus();
  }
});

// 窄的时候详情在下半边：抓着它的标题栏上下拖。
$("detail").addEventListener("pointerdown", (e) => {
  const header = e.target.closest("header");
  if (!header || e.target.closest("button")) return;
  header.setPointerCapture(e.pointerId);
  header.onpointermove = (m) => document.body.style.setProperty("--sheet", `${Math.min(Math.max(innerHeight - m.clientY, 120), innerHeight - 120)}px`);
  header.onpointerup = () => (header.onpointermove = null);
});

new ResizeObserver(drawAll).observe($("main"));
// 在跑的时候秒数要走。
setInterval(() => {
  const last = traj.turns.at(-1);
  if (!last || last.end != null || document.hidden) return;
  traj.dirty.add(last);
  changed();
}, 1000);

drawButtons();
dock.onConnect(async () => {
  if (at.id) return refresh();
  await loadThreads();
  const first = dock.activeThread ?? threads[0]?.id;
  if (first) await show(first, Boolean(dock.activeThread));
  else drawAll();
});
