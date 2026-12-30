// 插件网页里的 window.dock（src/features/plugins/bridge.ts）：把那段脚本放进假网页里真跑。
import assert from "node:assert/strict";
import { test } from "node:test";
import vm from "node:vm";
import { withBridge, type BridgeState } from "../src/features/plugins/bridge.ts";

const STATE: BridgeState = { activeThread: "t1", theme: "dark", connected: true, host: { name: "</script>我的服务器", remote: true } };
const tick = () => new Promise((r) => setTimeout(r, 0));

/** 一页假网页：`sent` 是它发给桌面端的，`push` 是桌面端推过去的。`navigator` 不给 = 认不出是不是点的（老 WebKit）。 */
function openPage(state = STATE, navigator: unknown = undefined) {
  const html = withBridge("<!doctype html><html><head><title>x</title></head><body></body></html>", "default-src 'none'", state, true);
  const script = /<script>([\s\S]*)<\/script><title>/.exec(html)![1];
  let receive: (e: unknown) => void = () => {};
  const sent: { id: number; method: string; params: Record<string, unknown> }[] = [];
  const parent = { postMessage: (m: (typeof sent)[number]) => sent.push(m) };
  const document = { documentElement: { dataset: {} as Record<string, string> } };
  const window: Record<string, any> = {};
  const addEventListener = (_: string, fn: typeof receive) => (receive = fn);
  vm.runInNewContext(script, { window, parent, document, addEventListener, navigator, console: { error() {} } });
  const push = (m: Record<string, unknown>, source: unknown = parent) => receive({ data: { dockBridge: 1, ...m }, source });
  return { html, dock: window.dock, sent, push, document };
}

test("开局就知道的：会话、主题、连的是哪台；名字里带标签也不会截断脚本", () => {
  const { dock, document, html } = openPage();
  assert.equal(dock.activeThread, "t1");
  assert.deepEqual({ ...dock.host }, STATE.host);
  assert.equal(document.documentElement.dataset.theme, "dark");
  assert.equal(html.split("</script>").length, 2, "只有收尾的那一个");
});

test("调插件的函数：带参数过去，结果或错误码回来", async () => {
  const { dock, sent, push } = openPage();
  const ok = dock.app.call("restart", { env: "test" });
  assert.deepEqual(JSON.parse(JSON.stringify(sent[0])), { dockBridge: 1, id: 1, method: "app.call", params: { name: "restart", args: { env: "test" }, clicked: true } });
  push({ id: 1, result: "好了" });
  assert.equal(await ok, "好了");
  const bad = dock.app.call("restart");
  push({ id: 2, error: { code: "app_error", message: "没有这个环境" } });
  await assert.rejects(bad, (e: any) => e.code === "app_error" && e.message === "没有这个环境");
  const cyclic: Record<string, unknown> = {};
  cyclic.self = cyclic;
  await assert.rejects(dock.app.call("restart", cyclic), "传不过去的当场报错，不是一直等");
  assert.equal(sent.length, 2);
});

test("调函数时说一声是不是用户刚点的：网页自己打开时、定时调的不算", () => {
  const userActivation = { isActive: false };
  const { dock, sent } = openPage(STATE, { userActivation });
  dock.onConnect(() => void dock.app.call("list"));
  userActivation.isActive = true;
  void dock.app.call("fix");
  assert.deepEqual(sent.map((m) => [m.params.name, m.params.clicked]), [["list", false], ["fix", true]]);
});

test("桥放进真的 <head>：<header>、注释里写着的不认", () => {
  const inject = (html: string) => withBridge(html, "default-src 'none'", STATE, false);
  const none = inject('<header class="top">标题</header><p>x</p>');
  assert.match(none, /^<!doctype html><html><head><meta http-equiv/, "没有 <head> 就放最前面");
  assert.match(none, /<body><header class="top">标题<\/header>/);
  const noted = inject("<!-- <head> 在下面 --><!doctype html><html><head lang='zh'><title>x</title></head></html>");
  assert.match(noted, /^<!-- <head> 在下面 --><!doctype html><html><head lang='zh'><meta http-equiv/);
});

test("onConnect：打开时一次，断线重连后再一次；断着登记的等连上才跑", async () => {
  const { dock, push } = openPage();
  let runs = 0;
  const seen: boolean[] = [];
  dock.on("connection", (on: boolean) => seen.push(on));
  dock.onConnect(async () => void (runs += 1));
  assert.equal(runs, 1);
  push({ push: "connection", payload: false });
  assert.equal(dock.connected, false);
  let late = 0;
  const off = dock.onConnect(() => void (late += 1));
  assert.deepEqual([runs, late], [1, 0]);
  push({ push: "connection", payload: true });
  assert.deepEqual([runs, late, dock.connected], [2, 1, true]);
  off();
  push({ push: "connection", payload: true });
  assert.deepEqual([runs, late], [3, 1]);
  assert.deepEqual(seen, [false, true, true]);
});

test("推送：按名字分给登记的人，一个抛错不连累别的；不是桌面端发的不认", async () => {
  const { dock, push, document } = openPage();
  const got: unknown[] = [];
  dock.app.on("status", () => {
    throw new Error("坏了");
  });
  const off = dock.app.on("status", (v: unknown) => got.push(v));
  push({ push: "app", payload: [{ name: "status", data: 1 }, { name: "other", data: 2 }, { name: "status", data: 3 }] });
  push({ push: "app", payload: [{ name: "status", data: 9 }] }, {});
  off();
  push({ push: "app", payload: [{ name: "status", data: 4 }] });
  await tick();
  assert.deepEqual(got, [1, 3]);
  // 老的 web 面板也用这一份：会话事件照旧一条条给。
  const events: unknown[] = [];
  dock.on("event", (e: unknown) => events.push(e));
  push({ push: "events", payload: ["a", "b"] });
  assert.deepEqual(events, ["a", "b"]);
  push({ push: "theme", payload: "light" });
  assert.deepEqual([dock.theme, document.documentElement.dataset.theme], ["light", "light"]);
});
