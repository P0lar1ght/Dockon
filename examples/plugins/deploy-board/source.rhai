// 部署看板（Dock App 示例，docs/DOCK-APP.md）。
//
// AI 的工具和网页的按钮调的是同一个 restart()，状态只有一份：AI 重启的网页马上变，你在网页上
// 点的 AI 下一步就知道。这里的「重启」是假的，只改存着的状态；换成真的，就在 restart() 里
// 用 host.call_tool("bash", …) 跑命令，或用 http_request 调接口。

fn envs(host) {
    host.load("envs") ?? [
        #{ id: "test", name: "测试环境", version: "1.4.0", running: false },
        #{ id: "prod", name: "正式环境", version: "1.3.2", running: true },
    ]
}

// by 是谁动的手："AI" 或 "你"。
fn restart(host, id, by) {
    let all = envs(host);
    let env = all.find(|e| e.id == id);
    if env == () { throw "没有这个环境：" + id; }
    host.save("envs", all.map(|e| { if e.id == id { e.running = true; } e }));
    host.save("last", by + "重启了" + env.name);
    host.app_emit("board", board(host));
    env.name + "重启好了，现在是 " + env.version
}

fn board(host) {
    #{ envs: envs(host), last: host.load("last") ?? "" }
}

fn lines(host) {
    envs(host).map(|e| e.name + "：" + if e.running { "正常" } else { "停了" } + "（" + e.version + "）")
        .reduce(|all, line| if all == () { line } else { all + "\n" + line })
}

#{
    inject: ["tools", "tui.slots"],
    apply: |host| {
        host.register_app(#{
            title: "部署看板",
            text: || lines(host),
            api: #{
                board: || board(host),
                restart: |args| {
                    let said = restart(host, args.env, "你");
                    // AI 不会一直盯着网页：记下来，它下一步开头就知道。
                    host.save("clicked", (host.load("clicked") ?? []) + [said]);
                    said
                },
            },
        });

        host.register_tool(#{
            name: "deploy_status",
            description: "看各环境现在的状态，并在桌面端打开部署看板。",
            parameters: #{ type: "object", properties: #{} },
            execute: |args| {
                host.open_app();
                lines(host)
            },
        });
        host.register_tool(#{
            name: "deploy_restart",
            description: "重启一个环境。",
            parameters: #{
                type: "object",
                properties: #{ env: #{ type: "string", "enum": ["test", "prod"] } },
                required: ["env"],
            },
            execute: |args| restart(host, args.env, "AI"),
        });

        host.on("agent/step-start", |s| {
            let clicked = host.load("clicked") ?? [];
            if !s.main || clicked.is_empty() { return (); }
            host.forget("clicked");
            "<system-reminder>\n用户刚在部署看板上操作过：" + clicked.reduce(|all, x| if all == () { x } else { all + "；" + x }) + "。\n</system-reminder>"
        });
    }
}
