// Dock App 的网页文件怎么取、什么时候算换了（src/features/plugins/appSite.ts）。
import assert from "node:assert/strict";
import { test } from "node:test";
import type { DockClient } from "../src/dock/client.ts";
import type { BridgeState } from "../src/features/plugins/bridge.ts";

const STATE: BridgeState = { activeThread: null, theme: "light", connected: true, host: { name: "本机", remote: false } };
const PAGE = Buffer.from("<html><head></head></html>").toString("base64");

/** 外壳那几个命令：记下摆了哪份、打开的是哪个入口。 */
const opened: string[] = [];
(globalThis as { window?: unknown }).window = {
  __TAURI_INTERNALS__: {
    invoke: async (cmd: string, args: { rev: string; entry?: string }) => {
      if (cmd !== "dock_app_open") return null;
      opened.push(args.entry!);
      return `dockapp://x/${args.entry}?${args.rev}`;
    },
  },
};

test("只把入口换成另一个网页（文件一个没变）也要重载；什么都没变就不动", async () => {
  const { openSite } = await import("../src/features/plugins/appSite.ts");
  const site = { entry: "index.html", files: ["index.html", "board.html"].map((path) => ({ path, size: 26, hash: "same", mime: "text/html" })) };
  let reads = 0;
  const call = async (method: string) => (method === "app/files" ? site : (reads++, { data: PAGE, eof: true }));
  const client = { gatewayId: "g", call } as unknown as DockClient;
  const open = (since: string | null) => openSite(client, "board", STATE, since, () => {});
  const first = (await open(null))!;
  assert.equal(await open(first.rev), null, "没变就不重载");
  site.entry = "board.html";
  const next = await open(first.rev);
  assert.ok(next && next.rev !== first.rev);
  assert.deepEqual(opened, ["index.html", "board.html"]);
  assert.equal(reads, 1, "内容一样的只取一遍");
});
