// 同一个 Dock App 开着几处，网关按连接只记一份（src/features/plugins/appWatch.ts）。
import assert from "node:assert/strict";
import { test } from "node:test";
import type { DockClient } from "../src/dock/client.ts";
import { appWatch } from "../src/features/plugins/appWatch.ts";

function connection() {
  const sent: string[] = [];
  const call = async (_: string, p: { id: string; on: boolean }) => void sent.push(`${p.id} ${p.on ? "收" : "退"}`);
  const client = { state: "open", call };
  return { client: client as unknown as DockClient, sent, drop: () => (client.state = "closed") };
}

test("最后一处收起才退掉：关掉一处，别处照样收得到", () => {
  const { client, sent } = connection();
  const [watchSide, closeSide] = appWatch(client, "deploy");
  watchSide();
  const [watchPage, closePage] = appWatch(client, "deploy");
  watchPage();
  closePage();
  assert.deepEqual(sent, ["deploy 收", "deploy 收"]);
  closeSide();
  assert.equal(sent.at(-1), "deploy 退");
  const [watch, close] = appWatch(client, "deploy");
  watch();
  close();
  assert.deepEqual(sent.slice(-2), ["deploy 收", "deploy 退"], "再开一次照旧");
});

test("别的 App、别的连接各算各的；断着的时候不发", () => {
  const [mac, server] = [connection(), connection()];
  const closers = [appWatch(mac.client, "a"), appWatch(mac.client, "b"), appWatch(server.client, "a")].map(([, close]) => close);
  closers[0]();
  assert.deepEqual([mac.sent, server.sent], [["a 退"], []]);
  mac.drop();
  closers[1]();
  assert.deepEqual(mac.sent, ["a 退"]);
});
