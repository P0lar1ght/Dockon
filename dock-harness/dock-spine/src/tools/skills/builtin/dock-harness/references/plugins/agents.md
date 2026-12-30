# 让别的 agent 干活：问一句、派子代理、另起会话、自己的目标流程

| 要的 | 用 |
| --- | --- |
| 分类、摘要、起标题，一句话的事 | `host.llm` |
| 换个模型来审、要它自己翻代码，等它回话 | 派子代理：`host.call_tool_result("task", …)` |
| 单独一页、用户看得见、能接着聊，或者并排跑几个 | `host.session_start` |
| 告诉**这个**会话里的 AI 去做件事 | `host.followup`（`host-api.md`） |
| 平台有自己的「什么算完成」，一轮轮推到完成 | `host.goal_claim` |

离线检查里没有真模型：`host.llm`、`task` 回的是一句 `echoed: …`，`host.session_*` 整组没有。审得对不对装进会话再看。

## 问一句：`host.llm`

```rhai
let verdict = host.llm(#{ system: "只回 SAFE 或 RISKY", prompt: "这条命令危险吗：" + cmd });
```

- 用**这一页**的模型，不带工具，不进会话日志，不计入 `/usage`。请求失败会抛错。
- 阻塞调用方：在钩子里调就卡住这一轮，写短。适合复审、分类、摘要、起标题。
- 默认最多等 120 秒，`#{ prompt, timeout_secs: 30 }` 自己定（1–600）；在钩子里还受钩子的总时限管
  （`hooks.md`「全部钩子的规矩」）。超时抛错。
- 它看不到文件、也换不了模型，要这两样就派子代理。

## 换个模型、自己去翻代码：派一个子代理

```rhai
let r = host.call_tool_result("task", #{
    description: "审提交前的改动",
    subagent_type: "review",            // 只读的审查 agent；当前预设得能派它
    model: "deepseek-flash",            // 可省：跟这个会话一样。写 config.toml 里的模型 id，写错会报出可用的
    run_in_background: false,           // 等它审完，当场拿到结果；不写就是后台跑，审完去叫 AI
    prompt: "审这份改动，只回 JSON 数组 [{\"file\":\"\",\"line\":1,\"text\":\"\"}]，没问题回 []：\n" + diff,
});
if r.is_error { throw "没审成：" + r.text; }
let said = r.text.split("<subagent_meta>")[0];                     // 后面跟着的是编号和用时
let json = regex_find("(?s)\\[.*\\]", said);                       // 它可能多说两句，或者包在代码围栏里
if json == () { throw "审完了，但没按格式回：" + said; }             // 别当成「没问题」
let found = parse_json(json);
```

- 放在工具里、网页调的函数里都行，跑几分钟也不会断；**别放在 `tools/pre-execute` 里等**（最多 60 秒）：先拒绝那次
  调用并说明「正在审，不用重试」，用 `host.after(1, || { … })` 挪到后台审，审完 `followup` 告诉 AI 可以提交了。
- 要它在用户看得见的单独一页里跑，用 `host.session_start`；它跑完时 `session/entry` 会来一条 `turn-end`
  （`host.view("session").session` 就是 `session_start` 回的 id），在那里取
  `host.history(#{ kind: "assistant", last: 1 })[0].text`。

## 驱动别的会话：`host.session_*`（多会话原语）

`followup` 只够得着这一页的会话树；要**另起会话**、并排跑几个、按自己的流程推进时用这组：

```rhai
let id = host.session_start(#{ prompt: "按工单 #42 修 bug", title: "工单 42" });
// 可选：from（从哪个会话分，默认这一页）、context: "fork"（带上那个会话的对话）| "empty"（默认）、
//       preset（只对 empty）、cwd
host.session_send(id, "验收没过：登录页还是 500，接着改");   // 在跑就排在后面，闲着就开一轮
for s in host.session_list() {                              // #{ id, identity, title, parent, root, status, started_by, tokens }
    if s.started_by == "my-plugin" && s.tokens > 2000000 { host.session_stop(s.id, true); }
}
host.session_max_running(2);                                // 经这里起的会话同时最多跑几个（默认 4）
```

- 起出来的是平级的独立会话（新开一页），来源记 `by: plugin`、插件 id；照样过工作区策略（git 项目隔离进工作树）。
- `context: "fork"`：新会话沿用来源最近一次实际发出的系统提示和工具表（冻结，不重拼），
  前缀和来源一致、打得中缓存；来源还没采样过就只带对话。
- **不问用户**：插件装上（项目插件首次加载点过头）就是被信任的代码，起会话、建工作树、
  花 token 都不再弹确认——这和模型提议 `detach` 要过权限门不同。要用户点头的流程自己用卡片问。
- 超过并发上限的先开好页、第一条消息排着，前面的跑完一轮再送（`status: "queued"`）。
- `tokens` 只报不管：到多少停由插件自己定。`session_stop(id, true)` 连从它分出去的会话一起停，排着的消息丢掉，会话不关。
- 只认开着的会话。所有插件都能用。`title` 是用户在侧栏看到的那个名字，还没说过话的是空串。

## 自己的目标流程（插件 goal）：`host.goal_claim`

平台有自己的「什么算完成」时，不用内置 `/goal`，挂在循环的环节上自己推：

```rhai
host.goal_claim("main");                       // 占住这一页：内置 /goal 这时起不来（同时只能有一个目标）
host.on("agent/step-start", |e| { if e.step == 0 { "目标：……（第 N 次验收）" } });
host.on("agent/turn-end", |e| {
    let v = host.call_tool_result("platform_check", #{ page: e.identity }).json;
    if v.pass { host.goal_release(e.identity); return; }   // () = 放行结束
    "验收没过：" + v.feedback                              // 返回一段话 = 同一轮里接着跑
});
```

- 内置目标在跑 / 暂停着、或别的插件占着时 `goal_claim` 报错；插件停了占用自动放开，重启时从 `host.load` 的状态重新占。
- 状态用 `host.save` 落盘。

