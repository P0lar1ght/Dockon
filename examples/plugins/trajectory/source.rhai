// 会话轨迹（Dock App，docs/DOCK-APP.md）。
//
// 网页从会话事件里看得到每一步说了什么、调了什么、花了多久。看不到的是每次请求的用量：那是插件才听得到的
// （session/entry）。这里记下来给网页画；AI 想知道这个会话慢在哪、贵在哪，查的也是这一份。
//
// 一个会话一份：rows 每次请求一行，tools_ms 是两次请求之间一共空了多久（工具在跑、在等用户），
// slow 是空得最久的几段，以及当时在干嘛。

// 一次请求一行。网页按这个次序拆（app/model.js 的 addUse）。
fn row(e, now) {
    let u = e.usage;
    [now, e.elapsed_ms ?? 0, u.prompt_tokens, u.cached_prompt_tokens, u.completion_tokens, u.reasoning_tokens, e.cost_usd ?? 0.0, e.model]
}

// 这次请求叫了什么工具，一句话。
fn asked(calls) {
    let a = calls[0].args;
    let what = a?.command ?? a?.file_path ?? a?.target_file ?? a?.url ?? a?.query ?? a?.description ?? "";
    let text = calls[0].name + " " + what;
    if text.len() > 80 { text = text.sub_string(0, 80) + "…"; }
    if calls.len() > 1 { text += `（一起的共 ${calls.len()} 个）`; }
    text
}

fn took(ms) {
    if ms < 60000 { `${ms / 100 / 10.0}s` } else { `${ms / 60000}m${ms / 1000 % 60}s` }
}

fn joined(list, by) {
    let all = "";
    for one in list { all += if all == "" { one } else { by + one }; }
    all
}

// host.save 的文件最多 1 MB：一共留八千次请求，超了先丢最久没动的会话。
fn trimmed(all) {
    let total = 0;
    for one in all.values() { total += one.rows.len(); }
    while total > 8000 && all.len() > 1 {
        let oldest = all.keys()[0];
        for id in all.keys() {
            if all[id].rows[-1][0] < all[oldest].rows[-1][0] { oldest = id; }
        }
        total -= all[oldest].rows.len();
        all.remove(oldest);
    }
    all
}

// 给 AI 和终端看的几句话。
fn summary(one) {
    if one == () { return "还没有记到请求：从装上这颗插件之后才开始记。"; }
    let sum = [0, 0, 0, 0, 0, 0, 0.0];
    let breaks = [];
    let before = ();
    for r in one.rows {
        for i in 1..7 { sum[i] += r[i]; }
        // 上一次发过的开头这次本该命中。上下文忽然变短的多半是压缩过，不算。
        if before != () && before[2] > 4000 && r[2] * 10 > before[2] * 6 && r[3] * 2 < before[2] {
            breaks.push(`上次发过 ${before[2]}，只命中 ${r[3]}，两次隔了 ${took(r[0] - r[1] - before[0])}`);
        }
        before = r;
    }
    let lines = [
        `记到 ${one.rows.len()} 次请求：模型一共 ${took(sum[1])}，工具在跑和等用户一共 ${took(one.tools_ms)}。`,
        `输入 ${sum[2]} token，${sum[3] * 100 / max(sum[2], 1)}% 命中缓存；输出 ${sum[4]} token。`,
    ];
    if sum[6] > 0.0 { lines.push(`花费 ${(sum[6] * 10000.0).round() / 10000.0} 美元。`); }
    if !one.slow.is_empty() { lines.push("最久的几步（含等用户点头）：" + joined(one.slow.map(|s| took(s[0]) + " " + s[1]), "；")); }
    if !breaks.is_empty() { lines.push(`缓存断了 ${breaks.len()} 次：` + joined(breaks, "；")); }
    joined(lines, "\n")
}

#{
    inject: ["tools", "tui.slots", "slash"],
    apply: |host| {
        let seen = #{ all: host.load("sessions") ?? #{}, last: () };
        let waiting = #{}; // 会话 → 上次请求收尾的时刻、叫了什么：下次请求来时算中间空了多久

        host.register_app(#{
            title: "会话轨迹",
            text: || summary(seen.all[seen.last ?? ""]),
            api: #{
                uses: |args| seen.all[args.session]?.rows ?? [],
                // 网页上点「问 AI」：送进当前会话，闲着就开一轮，在跑就下一步带上。
                ask: |args| host.followup("用户在「会话轨迹」里点了一步，想让你说说：" + args.about
                    + "。讲清楚这一步在干嘛；慢的说慢在哪，失败的说为什么、怎么办。只说，先别动手。"),
            },
        });

        host.on("session/entry", |e| {
            if !e.main || e.replay { return (); }
            let id = host.view("session").session;
            if e.kind == "turn-end" {
                waiting.remove(id);
                seen.all = trimmed(seen.all);
                host.save("sessions", seen.all); // 一轮存一次：每次请求都写盘太勤
            }
            if e.kind != "assistant" || e.usage == () { return (); }

            let now = unix_time_ms();
            let one = seen.all[id] ?? #{ rows: [], tools_ms: 0, slow: [] };
            if id in waiting {
                let gap = now - (e.elapsed_ms ?? 0) - waiting[id].since;
                one.tools_ms += gap;
                one.slow.push([gap, waiting[id].what]);
                one.slow.sort(|a, b| b[0] - a[0]);
                one.slow.truncate(5);
            }
            let r = row(e, now);
            one.rows.push(r);
            if one.rows.len() > 5000 { one.rows.remove(0); }
            seen.all[id] = one;
            seen.last = id;
            if e.tool_calls.is_empty() { waiting.remove(id); } else { waiting[id] = #{ since: now, what: asked(e.tool_calls) }; }
            host.app_emit("use", #{ session: id, row: r });
        });

        host.register_tool(#{
            name: "session_trajectory",
            description: "看这个会话的时间和钱花在哪：模型和工具各用了多久、最久的几步、缓存断在哪、一共花了多少；同时在桌面端打开「会话轨迹」给用户看。用户问为什么慢、为什么贵时用。",
            execute: |args| {
                host.open_app();
                summary(seen.all[host.view("session").session])
            },
        });
        host.register_slash(#{ command: "trajectory", kind: "slot", text: "trajectory", description: "打开会话轨迹：每一步花了多久、用了多少 token" });
    }
}
