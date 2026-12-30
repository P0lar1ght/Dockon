#!/usr/bin/env python3
"""在约定位置生成 Dock 扩展的最小骨架（能通过 `dock check`），已存在就拒绝、不覆盖。

用法：
  python3 scaffold.py preset   <id>   [--read-only] [--scope project|user] [--dir <项目根>]
  python3 scaffold.py workflow <name> [--scope ...] [--dir ...]
  python3 scaffold.py plugin   <id>   [--scope ...] [--dir ...] [--app]   # --app：带网页界面
  python3 scaffold.py skill    <name> [--scope ...] [--dir ...]

--scope project（默认）写到 <项目根>/.dock/…，user 写到 $DOCK_HOME（默认 ~/.dock）。
--dir 是项目根，默认当前目录。只用标准库。
"""

import argparse
import os
import re
import sys
from pathlib import Path

SLUG = re.compile(r"^[a-z0-9][a-z0-9-]{0,31}$")
PLUGIN_ID = re.compile(r"^[a-z][a-z0-9-]{1,31}$")
SKILL_NAME = re.compile(r"^[a-z0-9]+(-[a-z0-9]+)*$")
CJK = re.compile(r"^[\u4e00-\u9fff\u3400-\u4dbf\uf900-\ufaff]{1,16}$")


def fail(msg: str) -> None:
    print(f"✗ {msg}", file=sys.stderr)
    sys.exit(1)


def root_for(scope: str, project: Path) -> Path:
    if scope == "user":
        return Path(os.environ.get("DOCK_HOME") or Path.home() / ".dock")
    return project / ".dock"


def write_new(path: Path, text: str) -> None:
    if path.exists():
        fail(f"{path} 已经存在：不覆盖。要改它就直接编辑，要新的就换个名字。")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    print(f"✓ 写了 {path}")


def preset(root: Path, pid: str, read_only: bool) -> Path:
    if not (SLUG.match(pid) or CJK.match(pid)):
        fail(f"预设 id {pid!r} 不合法：小写字母、数字、-，字母或数字开头，最长 32；或 1–16 个汉字")
    if pid in ("roster", "general-purpose"):
        fail(f"{pid} 是 Dock 自己用的名字，换一个")
    old = root / "presets" / pid
    if old.exists():
        fail(f"{old} 已经存在（旧写法的目录）：要改它就直接编辑，要新的就换个名字")
    path = root / "presets" / f"{pid}.yml"
    tools = (
        """# 只读：不改项目。bash 只放行只读命令，别的都问用户；派出去的也只读。
read_only: true
tools:
  - read_file
  - grep
  - bash
  - send_message
"""
        if read_only
        else "# tools 不写 = 全部工具；写列表 = 允许名单（只用这台 Dock 的工具名）。\n"
    )
    write_new(
        path,
        f"""# 一个文件一个 agent，文件名就是 id（{pid}）。能直接对话，也能被派。
# 字段见 dock-harness 技能 references/presets.md。
name: {pid}
description: 一句话：什么活找它（别的 agent 按它决定派不派）
persona: |
  你是……（身份）。
  做事方式：……
  输出：……
  边界：……
{tools}# agents 不写 = 谁都能派；[] = 不派；列表 = 只派这几个（id）。
""",
    )
    return path


def workflow(root: Path, name: str) -> Path:
    if not SLUG.match(name):
        fail(f"工作流名 {name!r} 不合法：小写字母、数字、-")
    if name in ("deep-research", "code-review"):
        fail(f"{name} 是内置工作流的名字，换一个")
    path = root / "workflows" / f"{name}.js"
    write_new(
        path,
        f"""// 工作流 {name}。参考：dock-harness 技能 references/workflows-js.md。
// 冒烟：sh check.sh workflow <本文件> --args '{{"target": "src/"}}'
export const meta = {{
  name: '{name}',
  title: '给人看的名字',
  description: '一句话：这条流程做什么',
  examples: ['/{name} src/'],
  phases: [{{ title: '处理', detail: '这一步做什么，写给没看过脚本的人' }}],
}}

const target = args?.target ?? args?.query
if (!target) return {{ status: 'failed', summary: '请说要处理哪里' }}

phase('处理')
const report = await agent(
  `用 read_file / grep 读 ${{target}} 的真实代码，再回答：……。没读过代码之前不要下结论。`,
  {{ label: '处理员', title: '读代码，回答问题', access: 'read-only' }},
)
return {{ status: 'done', report }}
""",
    )
    return path


def plugin(root: Path, pid: str, app: bool) -> Path:
    if not PLUGIN_ID.match(pid):
        fail(f"插件 id {pid!r} 不合法：2–32 位，小写字母开头，只含 a-z 0-9 -")
    d = root / "plugins" / pid
    if d.exists():
        fail(f"{d} 已经存在：不覆盖")
    tool = pid.replace("-", "_")
    if app:
        # 一个能跑的小例子（读书清单）：换成自己的内容，样式表留着用。
        sample = Path(__file__).resolve().parent.parent / "examples" / "plugins" / "app"
        script = (sample / "source.rhai").read_text(encoding="utf-8")
        script = script.replace("books_add", f"{tool}_add").replace('command: "books"', f'command: "{pid}"')
        write_new(d / "source.rhai", script.replace('text: "books"', f'text: "{pid}"'))
        for name in ("index.html", "main.js", "style.css"):
            write_new(d / "app" / name, (sample / name).read_text(encoding="utf-8"))
        plugin_toml(d, pid)
        return d
    tool += "_hello"
    write_new(
        d / "source.rhai",
        f"""// 插件 {pid}。参考：dock-harness 技能 references/plugins.md。
// 检查：sh check.sh plugin <本目录> --call {tool} '{{"name":"Dock"}}'
// 装进会话：cordis_plugin {{ action: "reload", id: "{pid}" }}
#{{
    inject: ["tools"],
    apply: |host| {{
        host.register_tool(#{{
            name: "{tool}",
            description: "Say hello (scaffold; replace me)",
            parameters: #{{
                type: "object",
                properties: #{{ name: #{{ type: "string" }} }},
            }},
            execute: |args| {{
                let who = if args.name == () {{ "world" }} else {{ args.name }};
                "hello, " + who
            }}
        }});
    }}
}}
""",
    )
    plugin_toml(d, pid)
    return d


def plugin_toml(d: Path, pid: str) -> None:
    write_new(
        d / "plugin.toml",
        f"""# 目录名就是插件 id（{pid}）。每个键都可选。
name = "{pid}"
purpose = "一句话：这个插件做什么"

# 要访问的 HTTP 接口写在这里就不再逐次确认（只写主机名；*.x 只配子域）。
# [permissions]
# http = ["api.example.com"]
""",
    )


def skill(root: Path, name: str) -> Path:
    if not (SKILL_NAME.match(name) and len(name) <= 64):
        fail(f"技能名 {name!r} 不合法：小写字母、数字、-，不以 - 开头结尾、不含 --")
    d = root / "skills" / name
    if d.exists():
        fail(f"{d} 已经存在：不覆盖")
    write_new(
        d / "SKILL.md",
        f"""---
name: {name}
description: 做什么 + 什么时候用（用户会怎么说、什么场景）。模型只凭这一段决定用不用它，写具体、写得「推」一点。
---

# {name}

（祈使句写步骤；说清为什么。什么时候要先问用户写明。附属文件写清什么时候读：
`$SKILL_DIR/references/x.md`、`sh $SKILL_DIR/scripts/x.sh`。用户 /{name} 后面的话：$ARGUMENTS）
""",
    )
    return d


def main() -> None:
    ap = argparse.ArgumentParser(description="生成 Dock 扩展的骨架（不覆盖已有文件）")
    ap.add_argument("kind", choices=["preset", "workflow", "plugin", "skill"])
    ap.add_argument("id")
    ap.add_argument("--scope", choices=["project", "user"], default="project")
    ap.add_argument("--dir", default=".", help="项目根（默认当前目录）")
    ap.add_argument("--read-only", action="store_true", help="preset：只看不改的")
    ap.add_argument("--app", action="store_true", help="plugin：带网页界面（Dock App）")
    a = ap.parse_args()
    project = Path(a.dir).resolve()
    root = root_for(a.scope, project)
    if a.kind == "preset":
        out = preset(root, a.id, a.read_only)
        print(f"下一步：填好它，sh check.sh preset {out}；会话里 task(reload_roster: true) 刷新名册")
    elif a.kind == "workflow":
        out = workflow(root, a.id)
        print(f"下一步：写好脚本，sh check.sh workflow {out} --args '<JSON>'；之后 /{a.id} 运行")
    elif a.kind == "plugin":
        out = plugin(root, a.id, a.app)
        print(f"下一步：写好 source.rhai，sh check.sh plugin {out}；通过后 cordis_plugin reload {a.id}")
    else:
        out = skill(root, a.id)
        print(f"下一步：写好 SKILL.md，会话里 /{a.id} 试一次")


if __name__ == "__main__":
    main()
