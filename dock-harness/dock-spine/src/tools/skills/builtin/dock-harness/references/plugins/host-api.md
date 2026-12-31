# host：工具、数据、密钥、日志

签名以 `cordis_inspect what: "builtins"` 为准。
界面相关（斜杠、面板、设置卡、状态栏）见 `ui.md`；`host.on` 见 `hooks.md`；
HTTP 与编解码见 `http.md`。

| 调用 | 要 `inject` | 说明 |
| --- | --- | --- |
| `host.register_tool(#{ name, description, parameters, execute, view? })` | `tools` | 注册一颗模型工具，见下 |
| `host.call_tool(name, args)` | `tools` | 调一颗活着的工具，回文本；`args` 是 map 或 JSON 字符串。照样过权限门，见「哪些命令不弹确认」 |
| `host.call_tool_result(name, args)` | `tools` | 同上，回 `#{ name, text, json, is_error, images }`，见下 |
| `host.provide(name, map)` | — | 把一张 map 挂成命名服务（PluginBag）。重名失败；停包时撤掉 |
| `host.get(name)` | — | bag → map 的拷贝；活着的非 bag 服务 → `true`；没有 → `()` |
| `host.view(name)` | — | harness 状态的只读视图（`session` / `todos` / `goal` / `preset` / `instructions` / `memory` / `environment` / `chat` / `skills` / `workflows` / `roster` / `team` / `on_demand` / `mcp` / `diagnostics`，按这一页取），见 `hooks.md`「读状态」；没有这份视图抛错 |
| `host.history(filter?)` | — | 这一页模型看得到的历史（压缩、撤回之后是新的那份），见下 |
| `host.secret(name)` | — | 读密钥，见下 |
| `host.log(msg)` / `print(msg)` | — | 写日志。最近 20 行在 `cordis_inspect plugin: "<id>"` 里看得到：接住的错也留一行，不然没人知道 |

## 你的代码在替哪个会话跑

跑命令的目录、确认框弹在哪、`host.view` 读谁的、`host.followup` 叫醒谁，都按「这一刻的会话」算：

| 写在哪 | 算哪个会话 |
| --- | --- |
| 工具的 `execute`、`agent/*` 和 `tools/*` 钩子、卡片按钮、网页调的函数 | 正在跑的那个 |
| `session/entry` | 那一条所在的 |
| 在上面这些里用 `host.after` 挪到后台的 | 还是起它的那个，用户这会儿切到别处也不换；它关了才换最近的 |
| `apply` | 装上它的那个（或打开这个项目的那个）。项目插件在这里存一份 `let home = host.view("session").home;`，就是自己的项目 |
| 定时器、面板的 `render` / `view` / `on_key` | **最近打过交道的**：先是装上它的那个（或打开这个项目的那个），之后用户在哪个会话里说话、哪个会话调了它，就换成哪个。项目插件只认自己项目里的会话，一个都没打过交道就用项目里开着的 |

- 装在项目里的，装上就有会话可用：定时器里直接 `git status`、`host.followup` 都对。
- 装在用户级（`~/.dock/plugins`）的，Dock 刚启动、用户还没说过话时一个都没有：命令会跑在 Dock 自己的目录里
  （不是项目），`followup` 抛 `no page to send to`。先看 `host.view("session")?.turns ?? 0`，是 0 就等下一次。
- `home` 是项目目录；会话在临时工作树里跑时也是原来那个。
- 离线检查里有一个假会话接着，`card`、`followup` 照常用，跑完会把卡片和要送给 AI 的话列出来。

## `register_tool`

```rhai
host.register_tool(#{
    name: "memo_set",
    description: "Set the memo text",
    parameters: #{
        type: "object",
        properties: #{ text: #{ type: "string" } },
        required: ["text"]
    },
    execute: |args| { store.text = args.text; "ok" }
});
```

- `parameters` 是 **JSON Schema 的 map**，不是 JSON 字符串。
  根 `type` 为 `"object"`；`required` 里的名字必须在 `properties` 里。省略 = 空对象。
- `execute: |args|` 收到的是参数 map，返回字符串（别的类型会被转成字符串）。
  可选参数没传时取到的是 `()`，用 `args.x ?? 默认值`。模型一个参数都没给时 `args` 是空 map；
  给的参数不是合法 JSON（输出截断了）时工具不执行，模型收到一条错误。不收参数的工具写 `execute: || …`。
- 抛错 = 工具结果是一条 `Error: …`。给用户能照着做的提示时，**返回**字符串，别抛。
- `view: |tc| #{ … }`：自定义这颗工具在终端和 GUI 的卡片，同 `register_tool_view`（见 `ui.md`）。

### 插件工具的可见性

- 不进采样工具表：模型用 `search_tool` 找、`use_tool` 调；
  挂上卸下都不改工具表，不打掉前缀缓存。
- 绕过预设的工具允许名单（能力档位照查）。
- reload 之后同一轮就能验证：`use_tool { tool_name: "memo_set", tool_input: { text: "x" } }`。
- reload 换版 / disable 时一起撤掉；没有 `unregister_tool`。

## 用工具，别等新的 host 函数：`host.call_tool_result`

要读文件、跑命令、抓网页、操作浏览器、调某个 MCP 服务器，**调它的工具**：工具表里的每一颗
都能调，MCP 工具按 `mcp_<server>__<tool>` 的名字（`cordis_inspect what: "tools"` 列着）。
连着的 MCP 服务器若暴露了资源，可以用宿主工具
`list_resources` / `read_resource`（URI 不限 scheme，含 `skill://`）。
`server_name` 是配置里的服务名（例如 `sungods`），不是 `skill://` 的主机名。

```rhai
let listed = host.call_tool_result("list_resources", #{ server_name: "sungods" });
let skill = host.call_tool_result("read_resource", #{
    server_name: "sungods",
    uri: "skill://sungods-mcp/SKILL.md"
});
if skill.is_error { return skill.text; }
skill.text
```

```rhai
let r = host.call_tool_result("mcp_github__get_issue", #{ owner: "o", repo: "r", issue_number: 1 });
if r.is_error { return "没取到：" + r.text; }
let issue = r.json;          // 工具回的文本整段是 JSON 时已经解析好，不是就 ()
if issue == () { return r.text; }
issue.title
```

- `is_error`：注册表给的成败——被拒、被拦、报错、命令非零退出都是 `true`。别再按文本开头猜。
- `json`：文本**整段**是合法 JSON 时解析好的值，不是就 `()`。很多 MCP 工具回的是 JSON；
  `web_fetch` 不是（开头有一行 `HTTP 200 <url>`）——要调 JSON 接口用 `http_request`，再
  `parse_json(resp.body)`（`http.md`）。
- `name`：实际跑的那颗（被 `tools/pre-execute` 改道后是新名字）；`images`：回了几张图（像素拿不到）。
- 只要文本就用 `host.call_tool`，它没变。

### `bash` 回的是给模型看的文本

| 情况 | `text` |
| --- | --- |
| 不超过 20 KB | 一字不差，结尾换行、`\r\n` 都在。标准错误也混在里面，先后不一定：要拿来拆的，加 `2>/dev/null` |
| 超过 20 KB | 只剩开头 2 KB，加一句「输出太长…完整输出已写入：<路径>」；`json` 成了 `()`。大数据在命令里分页，一次不超过 20 KB |
| 没有输出 | 字面的 `(no output)`：按行拆之前先排除 |
| 退出码不是 0 | 开头一行 `exit exit status: N`，`is_error` 是 `true`。`grep` 没找到也是 1，别当成出错 |

每颗插件都用得上的两个小函数，抄走：

```rhai
// 拼进命令的每个变量都过一遍：文件名里的空格和单引号、网页传来的字，都变不成别的命令
fn quote(s) { let t = s; t.replace("'", "'\\''"); "'" + t + "'" }

// 跑一条命令回它的输出，没输出是空串，没成就抛出原因。why 是确认框里给用户看的一句话
fn sh(host, command, why) {
    let r = host.call_tool_result("bash", #{ command: command, description: why });
    if r.is_error { throw r.text; }
    if r.text == "(no output)" { "" } else { r.text }
}
```

### 哪些命令不弹确认

默认权限下，每条命令单独判：**只读的直接跑，别的弹一次确认**。拿不准就按要确认的算。

- 直接跑：`ls` `cat` `head` `tail` `wc` `stat` `du` `find`（不带 `-exec` / `-delete`）`grep` `rg` `sort` `uniq` `cut` `tr`
  `jq` `diff` `date` `ps` `shasum` `cd`；`git status|log|diff|show|grep|ls-files|rev-parse|branch --show-current…`（可带 `-C 目录`）；
  `gh run|pr|issue|release list|view`、`gh pr checks|diff`；`docker ps|logs|inspect`。用 `|` `&&` `;` 连起来的，每一段都得是。
  `2>&1`、`2>/dev/null`、`>/dev/null` 也行。
- 要确认：别的程序（`python3` `node` `sqlite3` `curl` `npm run`，**哪怕只是读**）；用 `>` 写文件、`$(…)`、`` `…` ``、
  `FOO=1 命令`、`git -c …`；碰 `.env`、`~/.ssh` 的。中文文件名别用 `git -c core.quotepath=off`：
  `git ls-files -z | tr '\0' '\n'`；`git grep -nz … | tr '\0' '\t'`（文件、行号、内容用制表符隔开）。
  接了 `| head` 就看不出前面那条失败了：先单独跑一条确认是不是仓库。
- 数据目录（`config.toml`、`plugin-state/` 在里面）写成 `"${DOCK_HOME:-$HOME/.dock}"`，不弹确认。只写 `$DOCK_HOME` 不行：
  桌面端里平常没有这个环境变量，展开是空的。
- 用户点「始终允许」，这个会话里**所有** `bash` 都不再问，AI 跑的也算。别为了自己省事劝用户点它。
- `plugin.toml` 只能免掉 HTTP 的确认，免不了命令的。
- 所以：会反复跑的（定时器、网页翻页、守门的钩子）尽量只用上面那些；做不到就先告诉用户「每点一下会问一次」，
  并一次多取一些，翻页、排序、搜索在网页里做。
- 插件自己跑的命令不在会话里留工具卡，只有弹过的确认会记一行：不弹确认的可以放心隔几秒查一次。

### 插件带自己的脚本

活重、或者要读 SQLite 这类二进制：写成 Python / Node 小脚本放在插件目录里，用 `bash` 跑。

```rhai
let dir = host.view("session").home + "/.dock/plugins/shop-db";      // 用户级的在 ~/.dock/plugins/<id>
let r = host.call_tool_result("bash", #{
    command: "python3 -I '" + dir + "/query.py' " + to_base64(req.to_json()),   // 参数走 base64，不怕引号和注入
    description: "只读查询 data/shop.db",                                        // 确认框里给用户看的一句话
});
```

脚本往 stdout 写一行 JSON，`r.json` 就是解析好的。它不在 reload 的快照和确认里：改了马上生效，也不会再问用户，
所以别让它做超出说好的事。

## 读模型看得到的历史：`host.history`

下一次采样会看到的那份历史（压缩、`/resume`、撤回之后就是新的那份），从旧到新。
页的认法同 `host.view`。没有会话时回空数组。

```rhai
let all = host.history();
let notes = host.history(#{
    kind: "reminder",                                          // 字符串或数组：user / assistant / tool / reminder
    prefix: "<system-reminder>\n# 长期记忆",
    last: 5                                                    // 过滤之后只要最后几条
});
```

每条的形状同 `session/entry`，不带页身份：

| `kind` | 字段 |
| --- | --- |
| `user` | `text` |
| `assistant` | `text`、`tool_calls`（`[#{ name, arguments, args }]`） |
| `tool` | `name`、`call_id`、`arguments`、`args`、`content`、`is_error` |
| `reminder` | `text` |

过滤字段类型不对、`kind` 为空或写了别的值都会抛错。用来「只发变了的部分」或「这段对话里说过没有」——自己不记状态。
自带插件 `harness` 就是这样还原模型眼里的记忆索引和 MCP 工具清单的。

## `host.secret(name)`

- 查找顺序：`$DOCK_HOME/secrets.json`（扁平 `name → string`，`0600`）
  → 环境变量 `DOCK_SECRET_<NAME>`（大写，非字母数字换成 `_`）。
- 有这个密钥、第一次用时会弹 `secret {name}` 权限确认（不显示值）；没有就直接抛，不弹。
- **「始终允许」只管点它的那个会话，关掉 Dock 就没了，也没有别的办法免掉**：定时器里要用密钥的，Dock 每次重开以后
  第一次到点会停在这句确认上，没人点就一直停着。如实告诉用户。
- 缺失或被拒都会**抛错**，不会返回空串。
- 名字：`[a-zA-Z][a-zA-Z0-9_-]{0,63}`。
- 只在运行期有：放进 `apply` / `execute`，不要写在顶层。
- 想让用户在设置页填，就声明设置卡里的 `secret` 字段（`ui.md`），
  它存在同一个 `secrets.json`、键名就是字段 `key`。

缺密钥时给出可操作的提示，而不是让模型反复撞同一个错：

```rhai
let token = ();
try { token = host.secret("github"); } catch (e) { }
if token == () {
    return "未配置 github 密钥：在设置页本插件的卡片里填，或 `/cordis set <插件 id> github <值>`";
}
```

## 主动找 agent：`host.followup`

```rhai
host.followup("CI 红了：main 上 build #812 失败，看一下日志");   // 返回 "woke" 或 "queued"
host.followup(identity, "…");                                    // 指定送到这棵会话树里的哪一页（钩子载荷里有 identity）
```

- 送进那一页的信箱（和后台任务跑完通知同一个）：那一页**在跑**就在下一步带上；
  **闲着**的主会话页就叫醒它开一轮——不用用户再发话。
- 用户点出来的（网页、卡片、面板上的按钮）每次都叫醒。插件自己发的（钩子、定时器、网页打开时自己调的），一页 5 秒内最多叫醒一次，多出来的返回 `"queued"`：不会叫醒 AI，要等那一页下次开轮才送到。几件事合成一条发。
- 不带 identity：送给「你的代码在替哪个会话跑」里说的那一个；一个都没有就抛 `no page to send to`。
- 带 identity：只能是那一页自己或它派出的子代理；别的会话、认不得的 id 会报错
  （`can only reach the session tree…`）。
- 模型看到的是「插件 X 送来的消息（不是用户发的消息）」。

## 定时器：`host.every` / `host.after`

```rhai
host.every(60, || { let r = http_request(#{ url: host.setting("status_url") }); … });
host.after(10, || { host.followup("十秒到了"); });
```

- `every` 最少 5 秒，`after` 最少 1 秒，都支持小数，最多 30 天（2592000 秒），超限报错。同时最多 16 个，`after` 跑完就让出来。插件停了 / reload 换版就取消。
- 慢活（让 AI 审一遍、下大文件）不想卡住当前这一轮，就 `host.after(1, || { … })` 挪到后台去跑，几分钟也行，结果照样
  `followup` 给起它的那个会话。reload、关掉 Dock 会丢掉它：存了盘的「进行中」要带上时间，太久的当没跑过。
- 一个定时器跑完一次才排下一次，不会叠着跑。但定时器、工具、钩子、网页调的函数**可能同时在跑**：
  一个键只让一处写（比如只有定时器写，别处只读），不然后存的会盖掉先存的。
- 回调不在任何一轮里：要让 agent 做事就 `host.followup`，要让用户看见就 `host.card` / `set_status`。
- 替哪个会话跑、在哪个目录，见上面「你的代码在替哪个会话跑」。盯一件事的插件就是它加 `followup`，三条别漏：

```rhai
host.every(60, || {
    let r = host.call_tool_result("bash", #{ command: "gh run list --limit 1 --json databaseId,conclusion" });
    if r.is_error { host.log("没查成：" + r.text); return; }        // 1. 没查成留一行，不然看着像没在跑
    let run = r.json[0];
    if run.conclusion != "failure" || host.load("told") == run.databaseId { return; }
    host.followup("CI 挂了，编号 " + run.databaseId + "，看日志修一下");
    host.save("told", run.databaseId);                              // 2. 送成了才记，3. 同一件事只说一遍
});
```

- 验证：先离线 `check.sh plugin <目录> --set time=00:00 --set bot_key=测试密钥 --tick`：不等时间、不碰用户的会话，
  每个定时器跑一次。没配置、到点了、对方报错各跑一遍。再装上，等它自己跑过一次，`cordis_inspect plugin: "<id>"`
  看状态项和日志；没接住的错在 `callback error` 那行。
- 「今天」按用户的时区算：`utc_now()` 只有 UTC，本地日期用 `date '+%F %T %z'` 这条命令拿（不弹确认）。

### 盯一个日志文件

记住读到第几行，每次只读新写完的整行。用到上面那两个小函数，命令都不弹确认：

```rhai
// 回新增的整行（一次最多 200 行，剩下的下次接着读）。读到哪儿存在 "at" 里；第一次从末尾开始，老的不算
fn new_lines(host, file) {
    let f = quote(file);
    let now = sh(host, "ls -i " + f + " && wc -l " + f, "看日志有没有新内容").split("\n");
    let id = now[0].split()[0];                                     // 文件编号：日志轮转换了新文件，它就变
    let total = parse_int(now[1].split()[0]);                       // 只数写完的行，写到一半的下次再说
    let at = host.load("at") ?? #{ id: id, line: total };
    if at.id != id || at.line > total { at = #{ id: id, line: 0 }; }
    let lines = [];
    while at.line < total && lines.len() < 200 {
        let n = min(20, total - at.line);                           // 20 行、每行最多 900 字节：不会超过 20 KB
        let part = sh(host, "tail -n +" + (at.line + 1) + " " + f + " | head -n " + n + " | cut -b1-900", "读日志新增的行");
        lines += part.split("\n").extract(0, n);
        at.line += n;
    }
    host.save("at", at);
    lines
}
```

- 文件还不在时 `sh` 会抛：接住，`host.log` 一行，下次再看。
- 多行的堆栈：遇到下一条带时间戳的行，或者这一轮没有新行了，才算完。没收完先不发，一批合成一条 `followup`。
- 「同样的错误」不能拿整行比：先去掉时间、把数字都换成 `N`（`regex_replace("\\d+", line, "N")`），
  再连上堆栈头几行一起比。
- 换文件时旧的那份可能还没读完：它多半改名成了 `<文件>.1`，编号没变，按编号认出来先读完再从头读新的。

## 跨重启的小存储：`host.load` / `host.save` / `host.forget`

```rhai
let n = (host.load("runs") ?? 0) + 1;
host.save("runs", n);
```

- 值是 JSON 能表示的（字符串、数字、布尔、数组、map）。整份 ≤ 1 MiB。
- 存在 `$DOCK_HOME/plugin-state/<id>-<目录指纹>.json`：不同项目里的同名插件各存各的；
  不写进项目目录（不会被提交）。
- reload、重启都在；删插件目录不会删它。离线检查读得到，写只在那一次检查里算数。
- 测试时存进去的要清掉（比如「这个错误说过了」），不然用户装上以后少收到一次：先 `cordis_plugin disable`，
  删掉那个文件，再 `reload`。插件开着时它在内存里有一份，直接删文件没用。

## 边界

- 求值器不是安全边界，信任级别与 `bash` 相同；同步步骤有操作数上限。
- 脚本不能 `ctx.plugin`、不能加载磁盘模块、不能 `eval`。
- 不要在 `apply` 外面做进程级副作用。
