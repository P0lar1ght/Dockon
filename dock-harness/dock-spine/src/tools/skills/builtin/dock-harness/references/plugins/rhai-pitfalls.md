# Rhai 坑位（按 Dock 用的 rhai 1.28 实测）

Rhai 长得像 JS / Rust，但不是。下面每条左边是会报错的写法。

## 语法

| 报错 / 现象 | 错的写法 | 对的写法 |
| --- | --- | --- |
| `Unexpected 'try'` | `let x = try { … } catch (e) { … };` | `try` 只能当语句：`let x = (); try { x = f(); } catch (e) { x = "失败"; }` |
| `Function definitions must be at global level` | 在 `apply` / 闭包 / 块里写 `fn g() {}` | `fn` 写在文件顶层，或改成闭包 `let g = \|a\| { … }; g.call(1)` |
| `Variable not found` 出现在顶层 `fn` 里 | 顶层 `fn` 用外面的 `host` / `store` / `const` | 顶层 `fn` 看不见外面的任何名字（`global::` 也不行）：当参数传进去 `fn fetch(host, q) { … }`；常量写成 `fn hint() { "…" }`。闭包里都看得见 |
| `Expecting ';' to terminate this statement` | 两条语句之间漏分号 | 除块里最后一个表达式外，每条语句以 `;` 结尾 |
| 同上，出在 map 字面量 | `{ a: 1 }` | map 字面量是 `#{ a: 1 }`；`{ }` 是语句块 |
| `'null' is a reserved keyword` | `null`（也没有 JS 那套空值） | 空值是 `()`，判断用 `x == ()` |
| `Expecting name of a variable`、`'go' is a reserved keyword` | 变量名、map 的键撞了保留字 | 换个名字，map 的键加引号 `"default": 1`。保留字：`until` `call` `go` `new` `default` `match` `case` `with` `use` `is` `var` `static` `goto` `package` `module` `super` `async` `await` `yield` `thread` `spawn` `void` `null` `nil` `public` `protected` `shared` `sync` `print` `debug` `this` `eval` `curry` `import` `export` `as` |
| `Expecting ';' to terminate this statement`，指在 `let mut` | `let mut x = 0;`（Rust 写法） | Rhai 的 `let` 本来就可变：`let x = 0;`；不可变用 `const` |

## 函数

| 报错 | 原因 | 用什么 |
| --- | --- | --- |
| `Function not found: is_string` | 没有 `is_string` / `is_map` 这类函数 | `type_of(x) == "string"`；其它类型名：`i64` `f64` `bool` `map` `array` `()` `Fn` `blob` |
| `Function not found: try_cast` / `key_of` … | Rust API 名，不是脚本函数 | 按类型分支用 `type_of`；遍历 map 用 `for k in m.keys() { … }` |
| `Function not found: xxx (())` | 参数是 `()`：上一步取了不存在的字段 | 先兜底：`args.q ?? ""`，或 `if x == () { … }` |
| `Function not found: slice (…)` | 没有 `slice` / `substring` | `s.sub_string(start, len)`；数组用 `a.extract(start, len)` |
| `Function not found: clean (&str …)`，明明写了 `fn clean(s)` | 自己写的 `fn` 不能当方法调：`s.clean()` 里 `s` 是 `this`，不是第一个参数 | `clean(s)` |
| 去完空白变成了 `()` | `s.trim()` 是**原地改**，返回 `()` | 先 `s.trim();` 再用 `s`；函数里先 `let t = s;` |

## 实测会话里模型专门写探针去试的

| 现象 | 原因 | 对的写法 |
| --- | --- | --- |
| `for e in list { e.x = 1; }` 之后 `list` 没变 | 循环变量也是副本 | `list = list.map(|e| { e.x = 1; e })`，或按下标改 `list[i].x = 1` |
| `fn fill(m) { m.x = 42; }` 调完 `m.x` 还是空 | 函数参数是**值拷贝**，改的是副本 | 返回新值：`fn fill(m) { m.x = 42; m }` 再 `m = fill(m)`；或者在 `apply` 里用闭包共享同一份 |
| `list.reduce(\|a, b\| a + "，" + b)` 开头多一个「，」 | 不给初值就从 `()` 开始，不是第一个元素 | 拼字符串用循环：`let s = ""; for x in list { s += if s == "" { x } else { "，" + x }; }`；求和给初值 `list.reduce(\|a, b\| a + b, 0)` |
| `Data race detected` | 两个函数同时用同一个共享变量，其中一个占着它跑慢活：`store.items.map(\|x\| host.call_tool(…))` 整段都占着 `store` | 先取出来再跑：`let items = store.items; items.map(…)`。`host` 没有这个问题 |
| `parse_json: 不是 JSON（…），开头是 "<html>…"` | 正文不是 JSON（403 的 HTML 错误页、空串） | 先看 `resp.ok` 和 `resp.headers["content-type"]`，不是 JSON 就把 `resp.status` 和正文前几十个字返回给用户 |

不确定某个函数在不在，查 `cordis_inspect what: "builtins"`（Dock 加的 host 与脚本函数），
其余是 Rhai 标准库。

## 好用、而且确实能用的

- 字符串拼数字：`"HTTP " + 404`、`404 + " 次"` 都行。
- 模板字符串：`` `共 ${n} 条` ``。
- 空值兜底：`m.x ?? "默认"`；安全取字段：`m?.x`。
- 取不存在的 map 键得到 `()`，不抛错。判断键在不在：`"a" in m` 或 `m.contains("a")`。
- 闭包按引用共享外层变量：在 `apply` 里 `let store = #{…}`，各个 `execute` 改的是同一份。
- `return` 可以在闭包里提前返回。
- `switch x { 1 => "a", _ => "b" }`、`for i in 0..n { }`、`s.split(",")`、`parse_int("42")`、`x.to_string()`。

## 限制

- 操作数有上限，死循环会被掐断；拦截钩子里尤其要短。
- 没有 `eval`。
- 字符串最长 1 MiB，map 最多 16384 个键。
