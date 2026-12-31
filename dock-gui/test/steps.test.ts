import assert from "node:assert/strict";
import { test } from "node:test";
import type { TurnItem } from "dock-core";

import { buildSteps, fitsRow, hasRail, kindOfCall, onRail, recoveredCalls, settledSteps, stepFacts, subjectOf, titleParts, toneOf } from "../src/dock/steps.ts";

const text = (id: string, t = id): TurnItem => ({ kind: "text", id, text: t });
const tool = (id: string, name: string, args: Record<string, unknown> = {}, status = "completed", at = 0): TurnItem =>
  ({ kind: "tool", id, name, arguments: args, output: "", status, startedAt: at, endedAt: at + 1000, images: [] }) as TurnItem;
const bash = (id: string, command: string, status?: string, at?: number) => tool(id, "bash", { command }, status, at);
const isApp = (i: TurnItem) => i.kind === "tool" && i.name === "app";

test("每说一句开一步，后面的工具归它；产物单独成段，回复不在轨上", () => {
  const items = [bash("c0", "ls"), text("a"), bash("c1", "make"), tool("app1", "app"), bash("c2", "make"), text("r")];
  const steps = buildSteps(items, 5, isApp);
  assert.deepEqual(steps.map((s) => [s.key, s.reply]), [["lead", false], ["a", false], ["r", true]]);
  assert.deepEqual(steps[1].parts.map((p) => [p.key, p.shown]), [["c1", false], ["app1", true], ["c2", false]]);
  assert.deepEqual(steps.map((s) => onRail(s, stepFacts(s))), [true, true, false]);
});

test("一轮往后长，已有的步和段 key 不变（不重挂）", () => {
  const items = [bash("c0", "ls"), text("a"), bash("c1", "make"), tool("app1", "app"), text("b"), bash("c2", "ls"), text("r")];
  let before: string[] = [];
  for (let n = 1; n <= items.length; n++) {
    let cut = n;
    while (cut > 0 && items[cut - 1].kind === "text") cut--;
    const keys = buildSteps(items.slice(0, n), cut, isApp).flatMap((s) => [s.key, ...s.parts.map((p) => `${s.key}/${p.key}`)]);
    assert.deepEqual(keys.slice(0, before.length), before);
    before = keys;
  }
});

test("只有系统提醒的开头不占一行", () => {
  const reminder = { kind: "systemReminder", id: "s", text: "x", truncated: false, chars: 1, placement: "preamble", at: 0 } as TurnItem;
  const [lead] = buildSteps([reminder, text("r")], 1, isApp);
  assert.equal(onRail(lead, stepFacts(lead)), false);
});

test("一句话收成一行；有排版、链接、分行、太长的留正文", () => {
  assert.equal(fitsRow("改好了，跑一下 `npm test` 确认。"), true);
  assert.equal(fitsRow("原因有两条：\n\n- 一\n- 二"), false);
  assert.equal(fitsRow("- 只有一条"), false);
  assert.equal(fitsRow("见 [说明](a.md)"), false);
  assert.equal(fitsRow("长".repeat(121)), false);
});

test("收成一行按占的宽度算：汉字占两份，七十来个字的说明留正文", () => {
  // 步骤行一行只放得下三十来个汉字：按字数算 120 会把这种整句截成半句。
  const mid = "我先把仓库里所有和登录相关的模块都翻一遍，确认 token 刷新逻辑到底放在哪一层，然后再决定是改中间件还是改客户端的重试策略，这样后面不会返工。";
  assert.equal(fitsRow(mid), false);
  assert.equal(fitsRow("汉".repeat(60)), true);
  assert.equal(fitsRow("汉".repeat(61)), false);
  // 英文照旧按字数。
  assert.equal(fitsRow("a".repeat(120)), true);
  assert.equal(fitsRow("a".repeat(121)), false);
});

test("标题去掉强调和收尾标点，行内代码单独给", () => {
  assert.deepEqual(titleParts("**看一下** `a_b*` 在哪："), [
    { text: "看一下 ", code: false },
    { text: "a_b*", code: true },
    { text: " 在哪", code: false },
  ]);
});

test("纯看的命令算搜 / 读，拼起来的照实算跑命令", () => {
  const kind = (c: string) => kindOfCall(bash("x", c) as Parameters<typeof kindOfCall>[0]);
  assert.equal(kind("rg steered src"), "search");
  assert.equal(kind("cd /a && cat b.ts"), "read");
  assert.equal(kind("cat a > b"), "run");
  assert.equal(kind("cargo test"), "run");
});

test("一步的小结：种类、次数、失败、用时", () => {
  const [mixed] = buildSteps([text("a"), bash("1", "rg x", "completed", 0), bash("2", "make", "failed", 2000), tool("3", "search_replace", {}, "completed", 5000)], 4, isApp);
  const f = stepFacts(mixed);
  assert.deepEqual([f.kind, f.calls, f.failed, f.ms, f.did], ["write", 3, 1, 6000, "3 次操作"]);
  const [one] = buildSteps([text("a"), bash("1", "make"), bash("2", "make")], 3, isApp);
  assert.equal(stepFacts(one).did, "2 条命令");
  const slow = { ...bash("3", "make"), endedAt: 9000 } as TurnItem;
  const [looked] = buildSteps([text("a"), bash("1", "ls"), bash("2", "ls"), slow], 4, isApp);
  assert.equal(stepFacts(looked).kind, "run");
  const [none] = buildSteps([text("a")], 1, isApp);
  assert.deepEqual([stepFacts(none).kind, stepFacts(none).ms, stepFacts(none).did], [null, 0, ""]);
});

test("失败后来做成了才算解决：同一条命令、同一个文件；先成后败、换了写法的照样算失败", () => {
  const items = [
    bash("1", "make", "failed"),
    bash("2", "make test", "failed"),
    tool("3", "search_replace", { file_path: "a.ts", old_string: "x" }, "failed"),
    tool("4", "read_file", { target_file: "b.ts" }, "failed"),
    bash("5", "make"),
    tool("6", "search_replace", { file_path: "a.ts", old_string: "y" }),
    tool("7", "search_replace", { file_path: "b.ts", old_string: "y" }),
    bash("8", "make", "failed"),
  ];
  const redone = recoveredCalls(items);
  assert.deepEqual([...redone].sort(), ["1", "3"]);
  const facts = buildSteps([text("a"), ...items], 9, isApp).map((step) => stepFacts(step, redone));
  const sum = (k: "failed" | "recovered") => facts.reduce((n, f) => n + f[k], 0);
  assert.deepEqual([sum("failed"), sum("recovered")], [3, 2]);
});

test("边跑边收：最近两步摊着，更早的收；还在跑、还在等批准的不收", () => {
  const settled = (items: TurnItem[]) => {
    let cut = items.length;
    while (cut > 0 && items[cut - 1].kind === "text") cut--;
    return settledSteps(buildSteps(items, cut, isApp));
  };
  assert.deepEqual(settled([text("a"), bash("1", "ls"), text("b"), bash("2", "ls")]), []);
  assert.deepEqual(settled([text("a"), bash("1", "ls"), text("b"), bash("2", "ls"), text("c")]), ["a"]);
  assert.deepEqual(settled([text("a"), bash("1", "ls", "running"), text("b"), bash("2", "ls"), text("c")]), []);
  const ask = { kind: "permission", id: "p", toolName: "bash", summary: "x", agentId: null, decision: null, always: false } as TurnItem;
  assert.deepEqual(settled([text("a"), ask, text("b"), bash("2", "ls"), text("c")]), []);
});

test("颜色只分看、改、跑、其他", () => {
  assert.deepEqual(["search", "read", "browse", "write", "run", "delegate", null].map((k) => toneOf(k as Parameters<typeof toneOf>[0])), ["look", "look", "look", "edit", "run", "other", "other"]);
});

const edit = (id: string, file: string) => tool(id, "search_replace", { file_path: file });
const calls = (items: TurnItem[], cut = items.length) =>
  buildSteps(items, cut, isApp).map((s) => s.parts.reduce((n, p) => n + p.items.filter((i) => i.kind === "tool").length, 0));

test("一直不说话：换了一类事另起一段，一直是一类的到上限也另起", () => {
  const long = [bash("1", "rg a"), bash("2", "rg b"), bash("3", "cat c.ts"), edit("4", "x/a.ts"), edit("5", "b.ts"), edit("6", "c.ts"), bash("7", "npm test")];
  assert.deepEqual(calls(long), [3, 3, 1]);
  assert.deepEqual(calls(Array.from({ length: 14 }, (_, i) => bash(`${i}`, "rg x"))), [6, 6, 2]);
  // 看一眼改一下来回倒的，不会一次一段。
  assert.deepEqual(calls([bash("1", "rg a"), edit("2", "a"), bash("3", "rg a"), edit("4", "a"), bash("5", "rg a")]), [4, 1]);
});

test("说过话的一步里几次操作不拆，很长才拆", () => {
  assert.deepEqual(calls([text("a"), bash("1", "rg a"), bash("2", "rg b"), bash("3", "rg c"), edit("4", "a.ts"), bash("5", "make")]), [5]);
  assert.deepEqual(calls([text("a"), ...Array.from({ length: 12 }, (_, i) => bash(`${i}`, "make"))]), [8, 4]);
});

test("自动分段也只往后追加，前面的分法不变", () => {
  const cmds = ["rg a", "cat b", "ls", "make", "make", "rg c", "rg d", "cat e", "make", "cat f", "rg g", "rg h", "rg i", "rg j", "make"];
  const items = cmds.map((c, i) => bash(`c${i}`, c));
  let before: string[] = [];
  for (let n = 1; n <= items.length; n++) {
    const keys = buildSteps(items.slice(0, n), n, isApp).flatMap((s) => [s.key, ...s.parts.flatMap((p) => p.items.map((i) => `${s.key}/${p.key}/${"id" in i ? i.id : ""}`))]);
    assert.deepEqual(keys.slice(0, before.length), before);
    before = keys;
  }
});

test("并行派的几个产物不拆开", () => {
  const items = [...Array.from({ length: 5 }, (_, i) => bash(`${i}`, "rg x")), ...Array.from({ length: 4 }, (_, i) => tool(`a${i}`, "app"))];
  const steps = buildSteps(items, items.length, isApp);
  assert.deepEqual(steps.map((s) => s.parts.map((p) => [p.shown, p.items.length])), [[[false, 5]], [[true, 4]]]);
});

test("只有一段不画轨；两段以上或中途说过话才画", () => {
  const rail = (items: TurnItem[], cut: number) => hasRail(buildSteps(items, cut, isApp));
  assert.equal(rail([bash("1", "ls"), text("r")], 1), false);
  assert.equal(rail([text("r")], 0), false);
  assert.equal(rail([text("a"), bash("1", "ls"), text("r")], 2), true);
  assert.equal(rail([...Array.from({ length: 7 }, (_, i) => bash(`${i}`, "ls")), text("r")], 7), true);
});

test("没说话的段：标题写清对着什么", () => {
  const title = (...items: TurnItem[]) => stepFacts(buildSteps(items, items.length, isApp)[0]).title.map((p) => p.text).join("");
  assert.equal(title(edit("1", "src/a.ts"), edit("2", "src/a.ts"), edit("3", "b.ts")), "修改 a.ts b.ts");
  assert.equal(title(bash("1", 'rg -n "foo bar" src'), bash("2", "rg x"), bash("3", "rg y")), "查找 foo bar x 等");
  assert.equal(title(bash("1", "cd /x && cargo test -p a")), "运行 cargo test");
  assert.equal(title(bash("1", "ls"), bash("2", "ls -la")), "查找 2 次");
  const subject = (i: TurnItem) => subjectOf(i as Parameters<typeof subjectOf>[0]);
  assert.equal(subject(bash("1", "head -20 docs/README.md")), "README.md");
  assert.equal(subject(tool("1", "web_fetch", { url: "https://example.com/a?b=1" })), "example.com");
});

test("grep 没搜到不算失败；搜出错、别的命令退 1 照样算", () => {
  const failed = (command: string, output: string) => stepFacts(buildSteps([{ ...bash("1", command, "failed"), output } as TurnItem], 1, isApp)[0]).failed;
  assert.equal(failed("grep -rn foo .", "exit 1\n"), 0);
  assert.equal(failed("cd a && rg foo", "exit 1"), 0);
  assert.equal(failed("rg foo nope", "exit 2\nrg: nope: No such file"), 1);
  assert.equal(failed("grep foo a && make", "exit 1\nmake: error"), 1);
  assert.equal(failed("npm test", "exit 1"), 1);
});
