import assert from "node:assert/strict";
import { test } from "node:test";

import { IDLE_FOR_MS, IdleTracker, SNOOZE_MS, shouldPromptIdle } from "../src/dock/idleUpdate.ts";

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

test("App 开了很久才下好新版：从下好那一刻起算空闲，不马上弹", () => {
  const t0 = 1_000_000_000;
  const tracker = new IdleTracker(t0);
  // 开着 20 分钟，一直没下好（这段时间的输入没记）。
  assert.equal(tracker.shouldPrompt(t0 + 20 * 60_000, false, false), false);
  // 刚下好：不该立刻问。
  const readyAt = t0 + 21 * 60_000;
  assert.equal(tracker.shouldPrompt(readyAt, true, false), false);
  assert.equal(tracker.shouldPrompt(readyAt + IDLE_FOR_MS - 1, true, false), false);
  assert.equal(tracker.shouldPrompt(readyAt + IDLE_FOR_MS, true, false), true);
});

test("下好之后有输入就重新算；「稍后」压两小时", () => {
  const t0 = 1_000_000_000;
  const tracker = new IdleTracker(t0);
  assert.equal(tracker.shouldPrompt(t0, true, false), false);
  tracker.input(t0 + 9 * 60_000);
  assert.equal(tracker.shouldPrompt(t0 + IDLE_FOR_MS, true, false), false);
  assert.equal(tracker.shouldPrompt(t0 + 9 * 60_000 + IDLE_FOR_MS, true, false), true);
  const at = t0 + 30 * 60_000;
  tracker.snooze(at);
  assert.equal(tracker.shouldPrompt(at + IDLE_FOR_MS, true, false), false);
  assert.equal(tracker.shouldPrompt(at + SNOOZE_MS, true, false), true);
});
