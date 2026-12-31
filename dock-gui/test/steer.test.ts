import assert from "node:assert/strict";
import { test } from "node:test";
import { reduceThread, EMPTY_THREAD, type DockEvent, type ThreadState } from "dock-core";

import { steerContinues } from "../src/dock/steer.ts";

let seq = 0;
const feed = (state: ThreadState, event: Record<string, unknown>): ThreadState =>
  reduceThread(state, { threadId: "s", seq: ++seq, at: seq * 10, ...event } as unknown as DockEvent);

test("插话截开的那一段：插话接着跑时算还在跑，整串跑完才算结束", () => {
  seq = 0;
  let s = feed(EMPTY_THREAD, { method: "turn/started", turnId: "t1" });
  s = feed(s, { method: "item/tool_started", turnId: "t1", toolCallId: "c1", toolName: "bash", arguments: { command: "ls" } });
  s = feed(s, { method: "turn/completed", turnId: "t1", status: "completed", steered: true });
  assert.equal(s.turns.length, 1);
  assert.equal(s.turns[0].steered, true);
  // 下一段还没来：仍然算接着跑，别在这一下就折起来。
  assert.equal(steerContinues(s.turns, 0), true);

  s = feed(s, { method: "turn/started", turnId: "t2" });
  assert.equal(steerContinues(s.turns, 0), true);
  // 又插了一次话：链上每一段都还算在跑。
  s = feed(s, { method: "turn/completed", turnId: "t2", status: "completed", steered: true });
  s = feed(s, { method: "turn/started", turnId: "t3" });
  assert.equal(steerContinues(s.turns, 0), true);
  assert.equal(steerContinues(s.turns, 1), true);

  s = feed(s, { method: "turn/completed", turnId: "t3", status: "completed" });
  assert.equal(steerContinues(s.turns, 0), false);
  assert.equal(steerContinues(s.turns, 1), false);
  // 没被截开的那段不归这里管。
  assert.equal(steerContinues(s.turns, 2), false);
});
