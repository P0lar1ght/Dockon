// 示例 App「会话轨迹」（examples/plugins/trajectory/app）：会话事件怎么折成轮和步、每段时间归谁。
import assert from "node:assert/strict";
import { test } from "node:test";
import { axisOf } from "../../examples/plugins/trajectory/app/axis.js";
import { Trajectory, rowsOf, shares } from "../../examples/plugins/trajectory/app/model.js";

type Event = [at: number, method: string, payload?: Record<string, unknown>];

/** 一轮 `t1` 从 0 开始。推送和历史是一个形状：payload 加上序号和时刻。 */
function play(events: Event[], traj = new Trajectory(), seq = 0) {
  for (const [at, method, payload] of events) traj.feed(method, { turnId: "t1", seq: ++seq, timestamp: String(1000 + at), ...payload });
  return traj;
}
/** 插件记的一次请求：从 `from` 到 `to`。 */
const use = (from: number, to: number, input = 100, cached = 0) => [1000 + to, to - from, input, cached, 10, 0, 0.001, "m"];
const look = (traj: Trajectory) => traj.look(traj.turns[0]);
const spans = (traj: Trajectory) => look(traj).spans.map((s) => `${s.cat} ${s.from - 1000}-${s.to == null ? "" : s.to - 1000}`);
const tool = (traj: Trajectory, i = 0) => traj.turns[0].recs.filter((r) => r.kind === "tool")[i];
const sums = (traj: Trajectory, now = 0) => shares(traj.turns[0], look(traj), 1000 + now);

const START: Event[] = [[0, "turn/started"], [0, "item/user_message", { content: "修一下" }]];
const call = (at: number, id: string, args = {}): Event => [at, "item/tool_started", { toolCallId: id, toolName: "bash", arguments: args }];
const done = (at: number, id: string, status = "completed"): Event => [at, "item/tool_completed", { toolCallId: id, output: "ok", status }];

test("一步 = 等、想、写、几个一起跑的工具；同时跑的只算一份，加起来正好是这一轮的用时", () => {
  const traj = play([
    ...START,
    [500, "item/reasoning_delta", { delta: "先看" }], [900, "item/reasoning_delta", { delta: "看" }],
    [1000, "item/message_delta", { delta: "我来" }],
    call(1500, "a"), call(1500, "b"), done(2500, "b"), done(3500, "a"),
    [4000, "item/message_delta", { delta: "好了" }], [4500, "item/message_delta", { delta: "。" }],
    [4500, "turn/completed", { status: "completed" }],
  ]);
  assert.deepEqual(spans(traj), ["wait 0-500", "think 500-1000", "say 1000-1500", "tool 1500-3500", "tool 1500-2500", "wait 3500-4000", "say 4000-4500"]);
  assert.deepEqual(sums(traj), { tool: 2000, you: 0, model: 2500, mixed: 0, other: 0 });
  assert.equal(traj.turns[0].steps.length, 2);
  assert.deepEqual(rowsOf(traj.turns[0], look(traj)).map((r) => r.kind), ["think", "say", "tool", "tool", "say"]);
});

test("等你点允许、等你回答的时间不算工具的；你走开很久，轴上压短", () => {
  const hours = 7_200_000;
  const traj = play([
    ...START,
    call(1000, "a", { command: "npm test" }),
    [1010, "permission/requested", { requestId: "p1", toolName: "bash", summary: "$ npm test" }],
    [1010 + hours, "permission/resolved", { requestId: "p1", decision: "approve" }],
    done(3010 + hours, "a"),
    [3010 + hours, "turn/completed", { status: "completed" }],
  ]);
  assert.deepEqual(spans(traj), ["think 0-1000", "tool 1000-1010", `you 1010-${1010 + hours}`, `tool ${1010 + hours}-${3010 + hours}`]);
  assert.equal(sums(traj).you, hours);
  assert.equal(tool(traj).waits[0].decision, "允许");
  const axis = axisOf(traj.turns[0], look(traj), 0);
  assert.equal(axis.len, 3010 + 5000, "两小时压成 5 秒");
  for (const t of [0, 1000, 1010 + hours / 2, 2000 + hours]) assert.ok(Math.abs(axis.time(axis.at(1000 + t)) - 1000 - t) < 1, `${t} 换过去再换回来`);
});

test("用量按时刻挂到步上；什么都没说的请求单独一行；缓存断在哪", () => {
  const traj = play([
    ...START,
    call(1000, "a"), done(2000, "a"),
    [3000, "item/message_delta", { delta: "好了" }], [3500, "item/message_delta", { delta: "。" }],
    [3510, "item/system_reminder", { text: "记一下账", placement: "tail" }],
    [4500, "turn/completed", { status: "completed" }],
  ]);
  for (const row of [use(0, 1003, 9000), use(2005, 3503, 9100, 8960), use(3515, 4490, 9200, 1024)]) traj.addUse(row);
  assert.deepEqual(look(traj).spans.map((s) => s.cat), ["think", "tool", "wait", "say", "think"]);
  assert.deepEqual(traj.turns[0].steps.map((s) => s.use.input), [9000, 9100]);
  assert.deepEqual(rowsOf(traj.turns[0], look(traj)).map((r) => r.kind), ["tool", "say", "inject", "quiet"]);
  assert.deepEqual(traj.misses().map((m) => [m.prev.input, m.use.cached]), [[9100, 1024]]);
  traj.addUse(use(3515, 4490, 9200, 1024));
  assert.equal(traj.uses.length, 3, "重取时来过的不再加");
});

test("重开的会话只记了请求开始的时刻：没有用量就说分不开，有用量就分得开", () => {
  // 同一次请求的字和工具都是一个时刻；工具什么时候跑完是真的。
  const events: Event[] = [
    ...START,
    [5, "item/reasoning_delta", { delta: "想" }], call(5, "a"), done(9000, "a"),
    [9005, "item/message_delta", { delta: "好了" }], [12000, "turn/completed", { status: "completed" }],
  ];
  assert.deepEqual(spans(play(events)), ["mixed 0-9000", "think 9000-12000"]);
  const known = play(events);
  known.addUse(use(10, 8010));
  known.addUse(use(9010, 11990));
  assert.deepEqual(spans(known), ["think 5-8010", "tool 8010-9000", "think 9005-11990"]);
});

test("历史和推送重叠：见过的跳过；序号从头编说明会话重开过，要整份重取", () => {
  const events: Event[] = [...START, [500, "item/message_delta", { delta: "一二" }], [600, "item/message_delta", { delta: "三" }]];
  const traj = play(events);
  play(events.slice(2), traj, 2);
  assert.equal(traj.turns[0].recs.at(-1).text, "一二三");
  assert.equal(traj.feed("turn/started", { turnId: "t9", seq: 1, timestamp: "1" }), "reload");
});

test("实时才有的：参数边写边看，输出边跑边看；停下时没跑完的算停了", () => {
  const traj = play(START);
  const push = (at: number, method: string, payload: object) => traj.feed(method, { turnId: "t1", timestamp: String(1000 + at), ...payload });
  push(800, "item/tool_input_delta", { toolCallId: "a", toolName: "bash", delta: '{"comm' });
  push(1200, "item/tool_input_delta", { toolCallId: "a", toolName: "bash", delta: 'and"' });
  const rec = tool(traj);
  assert.deepEqual([rec.status, rec.draft, sums(traj, 1500).model], ["writing", '{"command"', 1500]);
  play([call(2000, "a", { command: "ls" })], traj, 2);
  push(2100, "item/tool_output_delta", { toolCallId: "a", delta: "一" });
  push(2200, "item/tool_output_delta", { toolCallId: "a", delta: "二" });
  assert.deepEqual([rec.status, rec.output, traj.turns[0].steps.length], ["running", "一二", 1]);
  play([[3000, "turn/completed", { status: "cancelled" }]], traj, 3);
  assert.deepEqual([rec.status, sums(traj)], ["cancelled", { tool: 1000, you: 0, model: 2000, mixed: 0, other: 0 }]);
});

test("有的模型服务每次都从头编号：同一个调用 id 再来一次是新的一次", () => {
  const traj = play([...START, call(1000, "call_0"), done(1500, "call_0"), call(2500, "call_0"), done(3000, "call_0", "failed")]);
  assert.deepEqual([tool(traj).status, tool(traj, 1).status, traj.turns[0].steps.length], ["completed", "failed", 2]);
});

test("压缩：推过程、历史里记一条、再推结果，合成一行；又压一次才是新的一行", () => {
  const traj = play(START);
  const push = (at: number, payload: object) => traj.feed("context/compacted", { turnId: "t1", timestamp: String(1000 + at), ...payload });
  const rows = () => traj.turns[0].recs.filter((r) => r.kind === "compact").map((r) => [r.at - 1000, r.end && r.end - 1000, r.data?.afterTokens]);
  push(100, { status: "running", beforeTokens: 90 });
  push(200, { status: "running", beforeTokens: 90 });
  play([[300, "item/compaction"]], traj, 2);
  push(310, { status: "completed", beforeTokens: 90, afterTokens: 20 });
  assert.deepEqual(rows(), [[100, 310, 20]]);
  push(900, { status: "running", beforeTokens: 80 });
  assert.deepEqual(rows(), [[100, 310, 20], [900, null, undefined]]);
  // 重开的会话没有推送，只有历史里那几条。
  assert.equal(play([...START, [300, "item/compaction"], [600, "item/compaction"]]).turns[0].recs.filter((r) => r.kind === "compact").length, 2);
});

test("子代理、改动反复推：改原来那条，不加新的，也不打断别的轮", () => {
  const traj = play([...START, [100, "turn/completed", { status: "completed" }], [200, "turn/started", { turnId: "t2" }]]);
  const push = (turnId: string, status: string) => traj.feed("subagent/updated", { turnId, timestamp: "1150", agent: { agentId: "x", status, startedAt: 1050, durationMs: 70 } });
  push("t1", "running");
  push("t2", "completed");
  assert.deepEqual(traj.turns.map((t) => t.recs.length), [1 + 1, 0]);
  const agent = traj.turns[0].recs[1];
  assert.deepEqual([agent.at, agent.end, agent.data.status], [1050, 1120, "completed"]);
  assert.deepEqual([look(traj).by.get(agent.id)[0].cat, sums(traj).other], ["aside", 100], "画得出来，但不占这一轮的时间");
});
