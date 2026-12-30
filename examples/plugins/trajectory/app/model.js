// 会话事件 → 轮、步、记录。只算不画：dock-gui/test/trajectoryApp.test.ts 直接测它。
//
// 轮 = 你说一句到它停下；步 = 问模型一次，加上它这次叫的工具；记录 = 列表里的一行。
// 事件一条条喂（feed），插件记的用量另外喂（addUse），两边按时刻对上。

/** 真模型不可能这么快（毫秒）。一步的事件全挤在这点时间里 = 重开的会话，只记了请求开始的时刻。 */
const INSTANT = 80;
/** 两边记的时刻能差多少（毫秒）。 */
const SLACK = 30;

export class Trajectory {
  turns = [];
  /** 每次请求的用量，按先后。 */
  uses = [];
  /** 变过的轮，画的人画完清掉。 */
  dirty = new Set();
  #turns = new Map();
  /** 工具调用 id → 最近那条：有的模型服务每次都从头编号，会重复。 */
  #calls = new Map();
  /** 反复推的（子代理、工作流…）→ 那一条。 */
  #keyed = new Map();
  /** 在等你的事：审批、提问的 id → 那段等待。 */
  #waits = new Map();
  #count = 0;
  #seq = 0;

  /** 喂一条事件。回 "reload" = 会话被重开过、序号从头编，得整份重取。历史和推送会重叠，见过的跳过。 */
  feed(method, p) {
    const seq = Number(p.seq) || 0; // 只推不记的（子代理、改动…）没有序号，同一个 id 反复推
    if (seq && seq <= this.#seq) return method === "turn/started" && !this.#turns.has(p.turnId) ? "reload" : "old";
    if (seq) this.#seq = seq;
    const on = EVENTS[method];
    if (!on || !p.turnId) return "skip";
    const at = Number(p.timestamp) || Date.now();
    const turn = this.#turns.get(p.turnId) ?? this.#open(p.turnId, at);
    on.call(this, turn, p, at);
    this.touch(turn);
    return "new";
  }

  touch(turn) {
    turn.rev += 1;
    this.dirty.add(turn);
  }

  #open(id, at) {
    const turn = { id, n: this.turns.length + 1, start: at, end: null, status: "running", error: "", title: null, recs: [], steps: [], edge: at, rev: 0 };
    this.turns.push(turn);
    this.#turns.set(id, turn);
    return turn;
  }

  add(turn, rec) {
    const r = { id: ++this.#count, turn, step: null, end: null, waits: [], rev: 0, ...rec };
    turn.recs.push(r);
    return r;
  }

  /** 反复推的：有就改，没有才加。 */
  put(turn, key, rec) {
    const had = this.#keyed.get(key);
    if (!had) return void this.#keyed.set(key, this.add(turn, rec));
    Object.assign(had, rec, { at: had.at, rev: had.rev + 1 });
    if (had.turn !== turn) this.touch(had.turn);
  }

  /** 还没跑完的那次调用。 */
  calling(id) {
    const r = this.#calls.get(id);
    return r?.end == null ? r : undefined;
  }

  /** 模型又被问了一次。`edge` 是上一件事结束的时刻：从那时起就在等它。 */
  step(turn) {
    const last = turn.steps.at(-1);
    if (last) last.close ??= turn.edge;
    const step = { n: turn.steps.length + 1, turn, edge: turn.edge, out: null, called: false, close: null, recs: [], tools: [], use: null };
    turn.steps.push(step);
    return step;
  }

  /** 模型正在说话的那一步：上一步叫过工具、或者中间夹了别的事，就是新的一步。 */
  talking(turn) {
    const last = turn.steps.at(-1);
    return last && !last.called && last.close == null ? last : this.step(turn);
  }

  say(turn, kind, p, at) {
    const step = this.talking(turn);
    let r = step.recs.at(-1);
    if (r?.kind !== kind) {
      r = this.add(turn, { kind, step, at, text: "" });
      step.recs.push(r);
    }
    r.text += p.delta ?? "";
    r.end = step.out = at;
    r.rev += 1;
  }

  tool(turn, step, p, at) {
    const r = this.add(turn, { kind: "tool", step, at, name: p.toolName, args: p.arguments ?? null, draft: "", output: null, status: "running" });
    this.#calls.set(p.toolCallId, r);
    step.recs.push(r);
    step.tools.push(r);
    return r;
  }

  /** 开始等你：能对上正在跑的工具就记在它身上，对不上单独一行。 */
  wait(turn, id, wait, owner, rec) {
    const r = owner ?? this.add(turn, { ...rec, at: wait.from });
    r.waits.push(wait);
    r.rev += 1;
    this.#waits.set(id, [r, wait]);
  }

  resolve(id, at, decision) {
    const [r, wait] = this.#waits.get(id) ?? [];
    if (!r) return;
    Object.assign(wait, { to: at, decision });
    if (r.kind !== "tool") r.end = at;
    r.rev += 1;
  }

  /** 上一次压缩已经有结果了，才算又压了一次。 */
  squeeze(turn, running, rec) {
    const last = turn.recs.findLast((r) => r.kind === "compact");
    const again = !last || (last.end != null && (running || last.data?.status !== "running"));
    if (again) this.add(turn, { kind: "compact", text: "", ...rec });
    else Object.assign(last, rec, { at: last.at, rev: last.rev + 1 });
  }

  /** 插件记的一次请求：`[收尾时刻, 毫秒, 输入, 命中缓存, 输出, 其中思考, 美元, 模型]`。 */
  addUse([at, ms, input, cached, output, thinking, usd, model]) {
    if (this.uses.length && at <= this.uses.at(-1).at) return;
    const use = { at, from: at - ms, ms, input, cached, output, thinking, usd, model };
    this.uses.push(use);
    const turn = this.turns.findLast((t) => t.start <= use.at);
    if (turn) this.touch(turn);
  }

  /** 一轮算好的样子：每步从哪到哪、用量、每段时间归谁。轮没变就用上次算的。 */
  look(turn) {
    if (turn.look?.rev !== turn.rev) turn.look = { rev: turn.rev, ...survey(turn, this.#usesOf(turn)) };
    return turn.look;
  }

  #usesOf(turn) {
    const from = this.uses.findIndex((u) => u.from > turn.start - INSTANT);
    if (from < 0) return [];
    const to = turn.end == null ? -1 : this.uses.findIndex((u, i) => i >= from && u.from >= turn.end);
    return this.uses.slice(from, to < 0 ? undefined : to);
  }

  /** 缓存没接上的请求：上一次发过的开头这次本该命中，却掉了一大半。压缩之后重来的不算。 */
  misses() {
    if (!this.uses.some((u) => u.cached > 0)) return [];
    const squeezed = this.turns.flatMap((t) => t.recs.filter((r) => r.kind === "compact").map((r) => r.at));
    return this.uses.flatMap((use, i) => {
      const prev = this.uses[i - 1];
      if (!prev || prev.input < 4000 || use.cached >= Math.min(prev.input, use.input) / 2) return [];
      return squeezed.some((t) => t > prev.at && t < use.at) ? [] : [{ use, prev }];
    });
  }
}

// ---- 事件 ----

const texted = (kind) =>
  function (turn, p, at) {
    this.add(turn, { kind, text: p.text ?? "", tokens: p.tokens, chars: p.chars, truncated: p.truncated, lead: p.placement === "preamble", at, end: at });
    settle(turn, at);
  };

/** 一件和模型输出无关的事发生了：下一步从这里开始等。 */
function settle(turn, at) {
  const last = turn.steps.at(-1);
  if (last) last.close ??= at;
  turn.edge = at;
}

/** 正在等批准的是哪颗工具：还没跑完、名字对得上，命令一样的优先。 */
function asking(turn, name, summary = "") {
  const open = turn.recs.filter((r) => r.kind === "tool" && r.end == null && r.waits.every((w) => w.to != null) && (r.name === name || r.args?.tool_name === name));
  return open.find((r) => r.args?.command && summary.includes(r.args.command)) ?? open[0];
}

const EVENTS = {
  "turn/started"(turn, p, at) {
    turn.start = turn.edge = at;
  },
  "item/user_message"(turn, p, at) {
    const r = this.add(turn, { kind: "user", text: p.content ?? "", at, end: at });
    turn.title ??= r;
    settle(turn, at);
  },
  // 子代理（或父代理）发来的一条：子代理跑完会叫醒主会话，这一轮就没有你说的话。
  "item/agent_message"(turn, p, at) {
    const r = this.add(turn, { kind: "agent", text: p.text ?? "", from: p.from, ran: p.durationMs, at, end: at });
    turn.title ??= r;
    settle(turn, at);
  },
  "item/reasoning_delta"(turn, p, at) {
    this.say(turn, "think", p, at);
  },
  "item/message_delta"(turn, p, at) {
    this.say(turn, "say", p, at);
  },
  // 模型正在写参数（只有实时才有）。
  "item/tool_input_delta"(turn, p, at) {
    let r = this.calling(p.toolCallId);
    if (r && r.status !== "writing") return;
    r ??= Object.assign(this.tool(turn, this.talking(turn), p, at), { status: "writing" });
    r.draft += p.delta ?? "";
    r.step.out = at;
    r.rev += 1;
  },
  "item/tool_started"(turn, p, at) {
    let r = this.calling(p.toolCallId);
    if (!r) {
      // 同一次请求里的几个工具挨着开始；前面的都跑完了又来一个，是模型又被问了一次。
      const last = turn.steps.at(-1);
      const same = last && last.close == null && (!last.called || last.tools.some((t) => t.end == null));
      r = this.tool(turn, same ? last : this.step(turn), p, at);
    }
    Object.assign(r, { at, args: p.arguments, draft: "", status: "running", rev: r.rev + 1 });
    if (!r.step.called) r.step.out = at;
    r.step.called = true;
  },
  // 命令一边跑一边吐的（只有实时才有）。
  "item/tool_output_delta"(turn, p) {
    const r = this.calling(p.toolCallId);
    if (!r) return;
    r.output = ((r.output ?? "") + (p.delta ?? "")).slice(-20_000);
    r.rev += 1;
  },
  "item/tool_completed"(turn, p, at) {
    const r = this.calling(p.toolCallId) ?? this.tool(turn, this.step(turn), p, at);
    Object.assign(r, { output: p.output ?? "", status: p.status ?? "completed", images: p.attachments?.length ?? 0, end: at, rev: r.rev + 1 });
    r.step.called = true;
    r.step.out ??= at;
    turn.edge = at;
  },
  "item/tool_approval"(turn, p) {
    const r = this.calling(p.toolCallId);
    if (r) Object.assign(r, { approval: p.reason, rev: r.rev + 1 });
  },
  "permission/requested"(turn, p, at) {
    const owner = p.agentId ? null : asking(turn, p.toolName, p.summary);
    this.wait(turn, p.requestId, { kind: "permit", from: at, to: null }, owner, { kind: "permit", text: p.summary || p.toolName });
  },
  "permission/resolved"(turn, p, at) {
    this.resolve(p.requestId, at, p.decision === "approve" ? "允许" : "拒绝");
  },
  "interaction/requested"(turn, p, at) {
    const owner = asking(turn, "ask_user_question") ?? asking(turn, "handoff_to_user");
    if (owner) owner.questions = p.questions;
    this.wait(turn, p.interactionId, { kind: "ask", from: at, to: null }, owner, { kind: "ask", text: p.questions?.[0]?.question ?? "", questions: p.questions });
  },
  "interaction/resolved"(turn, p, at) {
    this.resolve(p.interactionId, at, p.ok ? "答了" : "取消了");
  },
  "elicit/requested"(turn, p, at) {
    const owner = turn.recs.findLast((r) => r.kind === "tool" && r.end == null && JSON.stringify([r.name, r.args]).includes(`mcp_${p.server}__`));
    this.wait(turn, p.elicitId, { kind: "ask", from: at, to: null }, owner, { kind: "ask", text: p.heading || p.message || "", data: p });
  },
  "elicit/resolved"(turn, p, at) {
    this.resolve(p.elicitId, at, p.ok ? "答了" : "取消了");
  },
  "item/system_prompt": texted("system"),
  "item/system_reminder": texted("inject"),
  // 侧边聊天随时会写进来，模型可能正说着话：不打断这一步。
  "item/side_note"(turn, p, at) {
    this.add(turn, { kind: "note", text: p.text ?? "", at, end: at });
  },
  // 压缩：先推过程，做完了历史里记一条，最后再推一次结果。同一次的合成一条。
  "context/compacted"(turn, p, at) {
    const running = p.status === "running";
    this.squeeze(turn, running, { data: p, at, end: running ? null : at });
  },
  "item/compaction"(turn, p, at) {
    this.squeeze(turn, false, { at, end: at });
    settle(turn, at);
  },
  "subagent/updated"(turn, { agent = {} }, at) {
    const from = agent.startedAt || at;
    this.put(turn, `agent ${agent.agentId}`, { kind: "subagent", text: agent.description ?? "", data: agent, at: from, end: agent.status === "running" ? null : from + (agent.durationMs ?? 0) });
  },
  "workflow/updated"(turn, { run = {} }, at) {
    this.put(turn, `run ${run.runId}`, { kind: "workflow", text: run.name ?? "", data: run, at: run.startedAt || at, end: run.status === "running" ? null : at });
  },
  "turn/changes/updated"(turn, { changes = {} }, at) {
    this.put(turn, `changes ${turn.id}`, { kind: "changes", text: "", data: changes, at, end: at });
  },
  "turn/completed"(turn, p, at) {
    Object.assign(turn, { end: at, status: p.status ?? "completed", error: p.error ?? "" });
    settle(turn, at);
    // 停下时还没回来的：不会再有结果了。
    for (const r of turn.recs) if (r.kind === "tool" && r.end == null) Object.assign(r, { end: at, status: "cancelled", rev: r.rev + 1 });
  },
};

// ---- 每段时间归谁 ----

/**
 * 一轮里的每一段：`{ cat, from, to, rec }`，`to` 是 null 就是还没完。
 * wait 等第一个字、think 在想（或在写参数）、say 在写回复、tool 工具在跑、you 在等你；
 * mixed = 重开的老会话，只知道这一步从哪到哪，分不出模型和工具。
 */
function survey(turn, uses) {
  const silent = match(turn.steps, uses);
  const spans = [];
  const push = (cat, from, to, rec) => (to == null || to > from) && spans.push({ cat, from, to, rec });

  for (const step of turn.steps) {
    const { use, tools } = step;
    const last = step === turn.steps.at(-1) && turn.end == null;
    step.from = use ? Math.min(use.from, step.recs[0]?.at ?? use.from) : step.edge;
    const close = step.close ?? turn.end;
    // 事件全挤在开头，后面却还有一大段：这是重开的会话，说完的时刻要另外找。
    const stamped = step.out - step.from < INSTANT && (step.called ? tools.at(-1).end : close) - step.out > INSTANT;
    step.until = step.called ? step.out : last && step.close == null ? null : step.out;
    if (stamped && use) step.until = use.at;
    else if (stamped && !step.called) step.until = close;
    else if (stamped) {
      step.until = Math.max(...tools.map((t) => t.end ?? Infinity));
      push("mixed", step.from, Number.isFinite(step.until) ? step.until : null, step.recs[0]);
      continue;
    }

    const talk = step.recs.filter((r) => r.kind !== "tool");
    if (stamped || !talk.length) push("think", step.from, step.until, step.recs[0]);
    else {
      push("wait", step.from, talk[0].at, talk[0]);
      talk.forEach((r, i) => push(r.kind, r.at, talk[i + 1]?.at ?? step.until, r));
    }
    for (const r of tools) {
      if (r.status === "writing") continue;
      let at = Math.max(r.at, step.until ?? r.at);
      for (const w of r.waits) {
        push("tool", at, w.from, r);
        push("you", w.from, w.to, r);
        at = w.to ?? Infinity;
      }
      if (at < Infinity) push("tool", at, r.end, r);
    }
  }
  for (const r of turn.recs) if (r.kind === "ask" || r.kind === "permit") push("you", r.at, r.end, r);
  // 有的请求什么也没说（比如收尾记账）：钱照花，单独列出来。
  const quiet = silent.map((use) => ({ id: `quiet ${use.at}`, turn, kind: "quiet", text: "", step: null, use, waits: [], rev: 0, at: use.from, end: use.at }));
  for (const r of quiet) push("think", r.at, r.end, r);
  // 还在跑、手头又没有事：在等模型开口。
  if (turn.end == null && spans.every((s) => s.to != null)) push("wait", turn.edge, null, null);

  const by = new Map();
  for (const s of spans) if (s.rec) by.set(s.rec.id, [...(by.get(s.rec.id) ?? []), s]);
  // 子代理、工作流和主线一起跑：画得出来，但不占这一轮的时间。
  for (const r of turn.recs) if (r.kind === "subagent" || r.kind === "workflow") by.set(r.id, [{ cat: "aside", from: r.at, to: r.end, rec: r }]);
  return { spans, by, quiet, uses };
}

/**
 * 用量挂到步上：请求是在「上一件事刚结束」时发出去的，找开始时最近的那一步。一步只认第一次；
 * 开始时这一步已经说完了的（收尾记账那种请求）对不上，回出去单独列。
 */
function match(steps, uses) {
  for (const s of steps) s.use = null;
  let i = 0;
  return uses.filter((use) => {
    while (i + 1 < steps.length && steps[i + 1].edge <= use.from + SLACK) i += 1;
    const s = steps[i];
    if (!s || s.use || use.from > (s.out ?? 0) + INSTANT) return true;
    s.use = use;
    return false;
  });
}

/** 同一刻只算一份：有工具在跑就算工具，没有才算等你，再才算模型。剩下的零头是 Dock 自己的。 */
const RANK = ["tool", "you", "model", "mixed"];
export const groupOf = (cat) => (cat === "wait" || cat === "think" || cat === "say" ? "model" : cat);

export function shares(turn, look, now) {
  const end = turn.end ?? now;
  const edges = look.spans.flatMap((s) => [
    [s.from, 1, groupOf(s.cat)],
    [Math.min(s.to ?? now, end), -1, groupOf(s.cat)],
  ]);
  edges.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const live = { tool: 0, you: 0, model: 0, mixed: 0 };
  const sum = { tool: 0, you: 0, model: 0, mixed: 0, other: 0 };
  let at = turn.start;
  for (const [t, d, group] of [...edges, [end, 0, "tool"]]) {
    if (t > at) {
      sum[RANK.find((g) => live[g] > 0) ?? "other"] += t - at;
      at = t;
    }
    live[group] += d;
  }
  return sum;
}

// ---- 一轮里的行 ----

/**
 * 按模型实际看到的先后排：系统提示、对话开头的背景在前（收成一行），然后是其余的。
 * 中途换的系统提示留在原来的位置。
 */
export function rowsOf(turn, look) {
  const spoke = turn.recs.findIndex((r) => r.kind === "think" || r.kind === "say" || r.kind === "tool");
  const lead = turn.recs.filter((r, i) => (r.kind === "system" && (spoke < 0 || i < spoke)) || (r.kind === "inject" && r.lead));
  const rest = [...turn.recs.filter((r) => !lead.includes(r) && r !== turn.title), ...look.quiet].sort((a, b) => a.at - b.at);
  if (lead.length > 1) return [{ id: `lead ${turn.id}`, turn, kind: "lead", recs: lead, tokens: lead.reduce((n, r) => n + (r.tokens ?? 0), 0), waits: [], rev: lead.length, at: turn.start, end: turn.start }, ...rest];
  return [...lead, ...rest];
}
