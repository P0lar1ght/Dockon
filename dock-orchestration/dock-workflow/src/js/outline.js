// 画流程图用的假宿主：不真起 agent，只记下脚本要做什么。接在 prelude.js 的 `host` 上。
// 同时在等的 agent 攒成一批，由 `flush` 一起放行，所以「哪些是并着跑的」认得准。
((fill) => {
  "use strict";
  Error.stackTraceLimit = 60;
  const MAX_STEPS = 400;
  const steps = [];
  let waiting = [];
  let over = false;

  const record = (step) => {
    if (over) return;
    const at = /workflow\.js:(\d+)/.exec(new Error().stack);
    steps.push({ line: at ? Number(at[1]) : null, ...step });
    over = steps.length >= MAX_STEPS;
  };
  const never = () => new Promise(() => {});
  const plain = (text) => String(text).replace(/[{}]/g, "");

  const host = {
    agent: (json) => {
      const opts = JSON.parse(json);
      record({ type: "agent", opts });
      if (over) return never();
      const output = opts.output_schema
        ? JSON.parse(fill(JSON.stringify(opts.output_schema)))
        : `{${plain(opts.label ?? "上一步")}的回复}`;
      const reply = JSON.stringify({ result: { success: true, cancelled: false, output } });
      return new Promise((resolve) => waiting.push(() => resolve(reply)));
    },
    call: (kind, json) => {
      const { name } = JSON.parse(json) ?? {};
      if (kind === "budget") {
        const plenty = { total: 128, spent: 0, remaining: 128 };
        return JSON.stringify({ ...plenty, tokens: { total: 1e7, spent: 0, remaining: 1e7 } });
      }
      record({ type: "file", op: kind === "write_scratch_file" ? "write" : "read", name });
      return kind === "write_scratch_file" ? `{${plain(name)}的路径}` : `{${plain(name)}的内容}`;
    },
    // 停下等人，接着跑时从这儿往下走：图上后面的步骤照画。
    pause: (kind, message) => record({ type: "pause", kind, message }),
    phase: (title) => record({ type: "phase", title }),
    log: (text) => record({ type: "log", text }),
  };

  return {
    host,
    /** 没给的参数：要哪个都给一个占位。 */
    args: new Proxy({}, { get: (_, key) => (typeof key === "string" ? `{${key}}` : undefined), has: () => true }),
    /** 把等着的那一批放行。没有在等的就是走到头了。 */
    flush: () => {
      const batch = waiting;
      waiting = [];
      record({ type: "batch" });
      batch.forEach((go) => go());
      return batch.length > 0 && !over;
    },
    steps: () => JSON.stringify(steps),
  };
});
