import assert from "node:assert/strict";
import { test } from "node:test";

import { IDLE_FOR_MS, SNOOZE_MS, shouldPromptIdle } from "../src/dock/idleUpdate.ts";

const base = { now: 1_000_000_000, lastInput: 1_000_000_000 - IDLE_FOR_MS, ready: true, busy: false, snoozedUntil: 0 };

test("新版下好、空闲够久、没会话在跑才问", () => {
  assert.equal(shouldPromptIdle(base), true);
  assert.equal(shouldPromptIdle({ ...base, ready: false }), false);
  assert.equal(shouldPromptIdle({ ...base, busy: true }), false);
  assert.equal(shouldPromptIdle({ ...base, lastInput: base.now - IDLE_FOR_MS + 1 }), false);
});

test("「稍后」压着的时候不问，过了再问", () => {
  const snoozedUntil = base.now + SNOOZE_MS;
  assert.equal(shouldPromptIdle({ ...base, snoozedUntil }), false);
  assert.equal(shouldPromptIdle({ ...base, now: snoozedUntil, lastInput: snoozedUntil - IDLE_FOR_MS, snoozedUntil }), true);
});
