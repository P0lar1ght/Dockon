// 读书清单：网页界面（Dock App）的骨架，scaffold.py plugin <id> --app 拷的就是它。
// 状态只有一份：AI 的工具和网页的点击都从 store 过，谁改了开着的网页都马上变。
fn books(host) { host.load("books") ?? [] }

fn store(host, list) {
    host.save("books", list);
    host.app_emit("books", list);
    list
}

#{
    inject: ["tools", "tui.slots", "slash"],
    apply: |host| {
        host.register_app(#{
            title: "读书清单",
            text: || "读书清单：" + books(host).len() + " 本",
            api: #{
                list: || books(host),
                add: |args| {
                    let title = args.title ?? "";
                    title.trim();
                    if title == "" { throw "书名不能为空"; }
                    let list = books(host);
                    list.push(#{ title: title, done: false });
                    store(host, list)
                },
                toggle: |args| {
                    let list = books(host);
                    if args.i >= list.len() { throw "没有这一本"; }
                    list[args.i].done = !list[args.i].done;
                    store(host, list)
                },
            },
        });
        host.register_slash(#{ command: "books", kind: "slot", text: "books", description: "打开读书清单" });
        host.register_tool(#{
            name: "books_add",
            description: "往读书清单里加一本，并在桌面端打开清单。",
            parameters: #{ type: "object", properties: #{ title: #{ type: "string" } }, required: ["title"] },
            execute: |args| {
                let list = books(host);
                list.push(#{ title: args.title, done: false });
                store(host, list);
                host.open_app();
                "加好了，共 " + list.len() + " 本"
            },
        });
    }
}
