// 流程脚本看得到的全部接口。`host` 是 Rust 递进来的几个原语（见 js/mod.rs），只活在这个
// 闭包里，脚本拿不到。改这里的行为要同步技能 references/workflows-js.md。
((host) => {
  "use strict";

  /** 脚本里的写法 → 引擎的字段名。认不得的键报错，不静默丢掉。 */
  const OPTIONS = {
    label: "label",
    title: "title",
    phase: "phase",
    role: "agent_type",
    agentType: "agent_type",
    model: "model",
    effort: "effort",
    maxOutputTokens: "max_output_tokens",
    access: "capability_mode",
    schema: "output_schema",
  };
  const PAUSE_KINDS = ["user", "back_off", "no_progress", "verification", "infra"];
  const MAX_ITEMS = 1024;

  /** 一个 agent 没做成。脚本可以 catch；`parallel` / `pipeline` 里它变成 null。 */
  class AgentError extends Error {
    constructor(label, reason, cancelled, site) {
      super(`${label || "agent"} 没做成：${reason}`);
      this.name = "AgentError";
      this.label = label || null;
      this.reason = reason;
      this.cancelled = cancelled;
      // 等回来之后栈里已经没有脚本那一层了：用发起时的位置，报错才说得出第几行。
      this.stack = site;
    }
  }

  const text = (value) =>
    typeof value === "string" ? value : value === undefined ? "undefined" : JSON.stringify(value, null, 2);

  const wire = (prompt, options) => {
    if (typeof prompt !== "string" || !prompt.trim()) {
      throw new TypeError("agent() 的第一个参数是任务说明，要是不为空的字符串");
    }
    if (options === null || typeof options !== "object" || Array.isArray(options)) {
      throw new TypeError("agent() 的第二个参数要是对象，如 { label: \"调研员\", schema: {…} }");
    }
    const out = { prompt };
    for (const [key, value] of Object.entries(options)) {
      const name = Object.hasOwn(OPTIONS, key) ? OPTIONS[key] : null;
      if (!name) {
        throw new TypeError(`agent() 不认得选项 ${key}；可用：${Object.keys(OPTIONS).join("、")}`);
      }
      if (value === undefined || value === null) continue;
      if (Object.hasOwn(out, name)) throw new TypeError(`agent() 的 role 和 agentType 是一回事，只写一个`);
      out[name] = value;
    }
    if (Array.isArray(out.model)) {
      const [first, ...rest] = out.model;
      if (!first) throw new TypeError("agent() 的 model 写成一串时至少要有一个");
      out.model = first;
      out.fallback_models = rest;
    }
    return out;
  };

  const agent = async (prompt, options = {}) => {
    if (prompt !== null && typeof prompt === "object") {
      const { prompt: task, ...rest } = prompt;
      return agent(task, rest);
    }
    const request = wire(prompt, options);
    const site = new Error().stack;
    const reply = JSON.parse(await host.agent(JSON.stringify(request)));
    if (reply.error !== undefined) throw new AgentError(request.label, reply.error, false, site);
    const { success, cancelled, output } = reply.result;
    if (!success) throw new AgentError(request.label, text(output), cancelled, site);
    // 没给 schema 就是一段文字：宿主会把长得像 JSON 的回复解析掉，这里还原，免得同一句
    // agent() 有时回字符串、有时回对象。
    return request.output_schema === undefined ? text(output) : output;
  };

  const items = (what, list) => {
    if (!Array.isArray(list)) throw new TypeError(`${what}() 的第一个参数要是数组`);
    if (list.length > MAX_ITEMS) {
      throw new RangeError(`${what}() 一次最多 ${MAX_ITEMS} 项（这次 ${list.length}）`);
    }
    return list;
  };

  /** 只把「agent 没做成」变成 null 并留一条日志；脚本自己的错照样抛出去。 */
  const settle = (what, runs) =>
    Promise.all(
      runs.map(async (run, index) => {
        try {
          return await run();
        } catch (error) {
          if (!(error instanceof AgentError)) throw error;
          host.log(`${what} 第 ${index + 1} 项：${error.message}`);
          return null;
        }
      }),
    );

  const parallel = async (tasks) =>
    settle(
      "parallel",
      items("parallel", tasks).map((task) => {
        if (typeof task === "function") return task;
        if (typeof task === "string" || typeof task?.prompt === "string") return () => agent(task);
        if (typeof task?.then === "function") return () => task;
        throw new TypeError("parallel() 的每一项要是 { prompt, … }、() => agent(…) 或 agent(…)");
      }),
    );

  const pipeline = async (list, ...stages) => {
    if (!stages.length || stages.some((stage) => typeof stage !== "function")) {
      throw new TypeError("pipeline(列表, 第一步, 第二步, …) 的每一步要是函数");
    }
    return settle(
      "pipeline",
      items("pipeline", list).map((item, index) => async () => {
        let value = item;
        for (const stage of stages) value = await stage(value, item, index);
        return value;
      }),
    );
  };

  const pause = async (message, kind = "user") => {
    if (!PAUSE_KINDS.includes(kind)) {
      throw new TypeError(`pause() 的种类要是 ${PAUSE_KINDS.join("、")}（收到 ${kind}）`);
    }
    await host.pause(kind, String(message));
  };

  const log = (...parts) => host.log(parts.map(text).join(" "));

  Object.assign(globalThis, {
    AgentError,
    agent,
    parallel,
    pipeline,
    pause,
    log,
    phase: (title) => host.phase(String(title)),
    budget: async () => JSON.parse(await host.call("budget", "null")),
    writeScratch: (name, content) =>
      host.call("write_scratch_file", JSON.stringify({ name: String(name), content: text(content) })),
    readScratch: (name) => host.call("read_scratch_file", JSON.stringify({ name: String(name) })),
    console: { log, info: log, warn: log, error: log, debug: log },
  });

  // 续跑靠「同样的输入走出同样的调用」，时间和随机数会让它对不上。
  const refuse = (what) => () => {
    throw new Error(`${what} 在流程脚本里不可用：续跑时要能重走一遍。需要的话从 args 传进来`);
  };
  const RealDate = Date;
  const clock = refuse("当前时间");
  function FixedDate(...args) {
    if (!new.target || !args.length) clock();
    return Reflect.construct(RealDate, args, new.target);
  }
  FixedDate.prototype = RealDate.prototype;
  Object.defineProperty(RealDate.prototype, "constructor", { value: FixedDate });
  globalThis.Date = Object.assign(FixedDate, { UTC: RealDate.UTC, parse: RealDate.parse, now: clock });
  Math.random = refuse("Math.random()");
  delete globalThis.performance;
});
