# dock-spine

Five named Cordis services (DSH plugin seams) plus one Grok-shaped turn driver.

| ctx key | Fake | Role |
|---|---|---|
| `sessions` | disk + memory log | Grok conversation persist (`$DOCK_HOME/sessions/<cwd>/<id>/chat_history.jsonl`) |
| `llm` | echo / text stub, or `HttpSampler` | Grok-shaped sampler; `[model.<id>].api_backends` declares which wires the endpoint speaks (`responses` default / `chat_completions` / `messages`), `/protocol` picks among them at runtime |
| `tools` | echo, or Grok workspace tools (`--features grok`) | Grok ToolBridge execute |
| `systemPrompt` | fixed string | Assemble facade: live-look `"context"` then `system-prompt/assemble` |
| `context` | empty `ContextBook` | Prompt fragments (`set_base` / `section`) + occupancy `window()` |
| `agents` | in-memory registry | Grok `Agent` handle + DSH registry |
| `agentLoop` | **the** loop plugin | Grok `handle_prompt` one inner-loop step |

The loop injects the five services and live-looks them up. Replace the driver by swapping **only** the `agent-loop` plugin.

One round: `agent/pre-step` → assemble prompt → `session/start` (first sample of a session only) → `model/switch` (only when the page's model / effort / preset changed) → `agent/step-start` → `llm/request` → sample (`llm/stream`) → `tools/pre-execute` → `permission/request` (only when a person would be asked) → `tools/execute` → `agent/step-end` → `agent/step-start` → sample again until text, then `agent/turn-end` decides whether the turn is really over. Compaction runs `compact/pre` / `compact/post` around itself.

```rust
let root = cordis::Context::new();
dock_spine::install_spine(&root).await?;
let reply = root.require::<LoopHandle>(AGENT_LOOP)?.run("hello").await?;
println!("{reply}");
```

`install_spine` keeps the echo fakes for unit tests. `install_workspace(cwd)` swaps in Grok `list_dir` / `read_file` (feature `grok`, on by default):

```bash
cargo run --example run -- "列出仓库文件"
```

The product tree (`install_app`) lives one crate up, in `dock-plugins`: spine's `install_services` plus the plugin host and the bundled `harness` plugin, which supplies the system prompt, conventions, memory and the loop guard.
