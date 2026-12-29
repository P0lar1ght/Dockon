# 工作流：JS 脚本

工作流是一段 JS，用 `agent()` 指挥子代理，由 `workflow` 工具在后台跑。顺序、并行、重试、什么时候停，都由脚本决定；中间结果留在脚本的变量里，只有最后的结果回到对话。

内置的 `/code-review`、`/deep-research` 也是这么写的，不能用同名的盖掉。老的 `.rhai` 工作流已经不支持：照这份改写成同名的 `.js`，别去修旧的。

**先判断值不值得写**：两三个子代理、一次性的活，直接用 `task` 派。要很多个、要互相核对、要反复跑，才写工作流。

## 流程

1. **问清**（一次问完）：要做什么、哪一步并着做、什么要核对、最后交什么、一次最多起几个子代理、放项目还是用户级。
2. **写草稿、冒烟**：`workflow` 工具传 `{ source: { type: "script", script }, args, validate_only: true }`。假结果按 `schema` 造，会真的走一遍脚本。
3. **贴整段脚本给用户，点头才写盘**：`python3 $SKILL_DIR/scripts/scaffold.py workflow <name> --scope project|user` 生成骨架，填好后 `sh $SKILL_DIR/scripts/check.sh workflow <文件> --args '<JSON>'`。
4. **问要不要真跑**。之后用 `/<name>` 启动。
5. **汇报**：文件在哪、冒烟到哪一步、哪些没验证、一次最多几个子代理。

位置：项目 `.dock/workflows/<name>.js`，用户 `~/.dock/workflows/<name>.js`。文件名和 `meta.name` 一样，小写字母、数字、连字符。

## 例子：并行找，逐条核对

```js
export const meta = {
  name: 'review-changes',
  title: '改动评审',
  description: '分方面评审一份改动，每条发现再派人证伪',
  examples: ['/review-changes HEAD~3..HEAD'],
  phases: [
    { title: '评审', detail: '每个方面派一个评审员通读改动' },
    { title: '核对', detail: '每条发现派一个质疑者去证伪' },
  ],
}

const target = args?.target ?? args?.query
if (!target) return { status: 'failed', summary: '请说要评审哪份改动' }

const FINDINGS = {
  title: '问题清单', type: 'object', required: ['findings'],
  properties: { findings: { title: '问题', type: 'array', maxItems: 8, items: {
    type: 'object', required: ['file', 'issue'],
    properties: { file: { type: 'string' }, issue: { type: 'string' } },
  } } },
}
const VERDICT = {
  title: '是否属实', type: 'object', required: ['real', 'evidence'],
  properties: { real: { type: 'boolean' }, evidence: { type: 'string' } },
}

phase('评审')
const reviews = await parallel(['正确性', '错误处理', '性能'].map((aspect) => ({
  prompt: `评审 ${target} 的${aspect}。先用只读工具读真实代码，再报具体问题；读过代码后，空清单也是有效答案。`,
  label: `评审员-${aspect}`, title: `查${aspect}`, access: 'read-only', schema: FINDINGS,
})))
const findings = reviews.filter(Boolean).flatMap((r) => r.findings)
log(`${findings.length} 条发现`)
if (!findings.length) return { status: 'clean', summary: '没有发现问题' }

phase('核对')
const verdicts = await parallel(findings.map((f) => ({
  prompt: `读 ${f.file}，想办法证明这条不成立：「${f.issue}」。拿到你自己查到的证据才把 real 设成 true。`,
  label: `质疑者-${f.file}`, title: f.issue, access: 'read-only', schema: VERDICT,
})))
const confirmed = findings.filter((_, i) => verdicts[i]?.real)
return {
  status: confirmed.length ? 'issues' : 'clean',
  summary: `${findings.length} 条里 ${confirmed.length} 条属实`,
  report: confirmed.map((f) => `- ${f.file}：${f.issue}`).join('\n'),
}
```

## 脚本里能用的

第一条语句是 `export const meta = { … }`，只写死值。认 `name` `title` `description` `whenToUse` `examples` `phases`（每项 `title`、`detail`），多写别的键整份加载失败。后面是普通 JS，可以直接 `await`、直接 `return`。

| 写法 | 做什么 |
| --- | --- |
| `await agent(任务, 选项?)` | 派一个子代理。给了 `schema` 得到对象，没给得到一段文字。没做成抛 `AgentError`（`label`、`reason`、`cancelled`） |
| `await parallel([…])` | 同时跑，全部有结果才往下。每项是 `{ prompt, …选项 }` 或 `() => agent(…)`。没做成的那项是 `null`，原因进日志 |
| `await pipeline(列表, 第一步, 第二步, …)` | 每项各走各的，不等别人。每步收到 `(上一步的结果, 原来那项, 序号)`。没做成的那项是 `null` |
| `phase(标题)` / `log(…)` | 换到下一步 / 给用户报一行进度（不进模型上下文）。标题要和 `meta.phases` 一字不差；一步里最后那条 `log` 是运行卡上这一步的结论 |
| `args` | 启动时给的参数，没给是 `{}`。`/名字 一段话` 时是 `{ query, objective }` |
| `await pause(要说的话)` | 停下来等用户；用户让接着跑时从这一句往下走 |
| `await budget()` | `{ total, spent, remaining, tokens: { total, spent, remaining } }`：子代理调用次数，和整条 run 的 token |
| `await writeScratch(名, 内容)` / `readScratch(名)` | 写 / 读这条 run 自己的草稿文件，前者返回绝对路径。报告写这儿 |
| `return 结果` | 收尾。界面认 `status` `summary` `path` `report`；大块结构化数据放 `data`，只给界面，不进对话。`status` 认得的词会翻成中文：`clean` 没问题、`issues` 有问题、`verified` 已核实、`partial` 部分完成、`failed` 失败、`ok` 完成；别的原样显示 |

`agent()` 的选项：

| 选项 | 说明 |
| --- | --- |
| `label` / `title` | 它是谁 / 它在做什么。都给用户看，并行的要各写各的 |
| `role` | 派哪个 agent（id，如 `explore`、`review`），得是当前预设能派的；不写用编码 |
| `model` / `effort` | 用哪个模型（对话开头「可选模型」里的 id）/ 推理强度。`model` 写成一串 `['a', 'b']`：前一个被限流就换下一个接着做。不写用起 run 时给的 `model`，再没有用角色文件的，最后跟会话 |
| `access` | `read-only` `read-write` `execute` `all`。读写和执行互不包含。只看不改的一律写 `read-only` |
| `schema` | 要它交回的 JSON Schema。不合格会让它重交一次 |
| `phase` | 归到哪一步，不写就是当前的 `phase()` |
| `maxOutputTokens` | 输出上限 |

写错选项名会直接报错。

几个上限：`parallel` / `pipeline` 一次 1024 项；同时在跑的默认 32 个（核少的机器更少），多的排队；草稿文件名不能带 `/`，最多 64 个、单个 10MB；日志留最近 50 条。工作流里的子代理不能再起工作流。

## 界面上的流程图

插件页和运行卡的「看流程」是拿假结果把脚本走几遍画出来的：派了谁、哪些同时跑、哪几步在重复、交回空清单或没给参数时在哪儿就结束。要画得好看：

- `label` 写成「角色-区别」，`title` 说它在做什么，`meta.phases` 每步写 `detail`；`dock check workflow` 会列出缺在哪一行。
- `schema` 里给顶层和字段写 `title`：图上「交出什么」和提示词里的占位都用它。
- 参数给默认值（`args?.files ?? []`）。直接 `args.files.map(…)` 在没给参数时会报错，图也就到那儿为止。

## 停了接着跑

做完的子代理结果都存在会话目录里。停掉、失败、到了上限、Dock 退出，都能接着跑：`workflow` 传 `{ source: { type: "resume", resume_from_run_id: "<run id 或名字>" } }`，或用户敲 `/workflow resume <名字>`。到上限停下的自动再给一倍，想自己定就传 `agent_budget` / `token_budget`；被限流的可以给 `model` 换一个，只影响还没做的。桌面端的运行卡上也有「接着跑」。

- 脚本从头再走一遍，已经做完的那几个直接用存下的结果，不重新花钱。
- 没做成的会重跑；它重跑之后才起的那些也重跑，因为它们当时看到的可能是失败的样子。
- 用的是启动那一刻的脚本和参数。改了脚本就是新的一次 run。
- 用户没说要接着跑，别自己接。

正因为要能重走一遍，脚本里没有当前时间、随机数、文件、命令和网络（`Date.now()`、`Math.random()` 会报错）。时间从 `args` 传，别的都交给子代理做。

## 容易错的

- **一口气起很多个，先想用哪个模型**：抽取、列清单、逐条跑一遍这类用便宜的，证伪、下结论用强的。都用同一个容易撞上每分钟的限流；撞上了会自己歇一会儿接着做，但会慢。
- **漏了 `await`**：脚本先结束，子代理被收掉。会报错并说有几个没等。
- **能用 `pipeline` 就别用两个 `parallel`**：两个 `parallel` 中间，快的都在等最慢的那个。只有后一步真的要看到前一步的全部结果（去重、排序）才隔开。
- **子代理看不到这场对话**，也看不到别的子代理。任务写完整：目标、范围、要交什么。
- **任务太短，子代理会交空卷**：只说一句「数一下 TODO」，它可能一个工具都不调就回空清单。写明先用什么工具看什么、什么样的空答案才算数。
- **别信「没发现问题」**：在任务里要求先读真实代码；要紧的结论另派一个去证伪。
- **没核成不等于核过了**：`parallel` 里没做成的是 `null`，写 `verdicts[i]?.real === true` 才算数，别把它从分母里悄悄去掉。
- **范围规则要脚本来守**：跟子代理说「只看 src 下面」，它照样会报别处的。对交回来的结果再 `filter` 一遍，丢了几条 `log` 出来。
- **自己加了上限要说**：只取前 20 条却不吭声，读起来像全看过了。
- **清单用最笨的办法定**：能从 `args` 给、能写死的就别派子代理去「决定范围」，把它们花在判断上。
- **循环要有头**：反复找的那种，记住见过的，连着两轮没有新的就停，再加一个最多几轮，并看一眼 `budget()`。每轮都有新的时它会一直跑：真跑过一条 9 分钟起了 35 个、用了 340 万 token 还没停。
- **起 run 时按任务给 `token_budget`**：默认 1000 万是兜底，到了会停下来问用户，做完的不丢。上面那条平均一个子代理约 10 万，照个数估；不打算让它一直跑的，给小一点。

```js
export const meta = {
  name: 'hunt', title: '反复找', description: '找到连着两轮没有新的为止',
  phases: [{ title: '找', detail: '几个猎手各找各的，见过的不再报' }],
}

const SCHEMA = {
  title: '线索', type: 'object', required: ['bugs'],
  properties: { bugs: { title: '缺陷', type: 'array', items: { type: 'string' } } },
}
const seen = new Set()
let quiet = 0
phase('找')
for (let round = 1; quiet < 2 && round <= 6; round++) {
  if ((await budget()).remaining < 3) break
  const found = await parallel(['按模块', '按错误处理'].map((way) => ({
    prompt: `第 ${round} 轮，${way}找缺陷。这些已经知道了，别再报：${[...seen].join('；') || '（还没有）'}`,
    label: `猎手-${way}`, title: `第 ${round} 轮 · ${way}`, access: 'read-only', schema: SCHEMA,
  })))
  const fresh = found.filter(Boolean).flatMap((f) => f.bugs).filter((bug) => !seen.has(bug))
  fresh.forEach((bug) => seen.add(bug))
  quiet = fresh.length ? 0 : quiet + 1
  log(`第 ${round} 轮：新找到 ${fresh.length} 条`)
}
return { status: seen.size ? 'issues' : 'clean', summary: `共 ${seen.size} 条`, report: [...seen].join('\n') }
```
