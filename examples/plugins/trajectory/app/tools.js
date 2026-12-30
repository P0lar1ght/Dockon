// 一颗工具在列表里怎么写：图标、名字、最要紧的那个参数。

const ICON = {
  bash: "bash", run_terminal_cmd: "bash", monitor: "bash", kill_task: "bash",
  read_file: "read", write_file: "write", search_replace: "edit", grep: "search", lsp: "search",
  web_fetch: "web", web_search: "web", x_search: "web",
  todo_write: "todo", update_goal: "todo", skill: "skill", workflow: "flow",
  task: "agent", send_message: "agent", list_agents: "agent", interrupt_agent: "agent", project_task: "agent",
  ask_user_question: "ask", handoff_to_user: "ask", search_tool: "search", memory_search: "note", memory_get: "note",
};
/** 哪个参数最能说明这次在干嘛：按这个次序找。 */
const TELLING = ["command", "target_file", "file_path", "path", "query", "url", "description", "name", "title", "message", "prompt", "code"];

/** 按需工具和 MCP 工具经 use_tool 转一道：看里面真正调的那颗。 */
export function called(rec) {
  const inner = rec.name === "use_tool" && rec.args?.tool_name;
  const name = inner || rec.name || "";
  const [, server, short] = /^mcp_(.+?)__(.+)$/.exec(name) ?? [];
  return { name: short ?? name, server, args: (inner ? rec.args.tool_input : rec.args) ?? {} };
}

export function toolIcon(rec) {
  const { name, server } = called(rec);
  return server ? "plug" : (ICON[name] ?? "tool");
}

export function brief(rec) {
  const { name, args } = called(rec);
  if (name === "grep") return [args.pattern, args.path].filter(Boolean).join("  在 ");
  if (name === "todo_write") return todos(args);
  if (Array.isArray(args.questions)) return args.questions.map((q) => q.question).join(" / ");
  const key = TELLING.find((k) => typeof args[k] === "string" && args[k]);
  const value = key ? args[key] : Object.values(args).find((v) => typeof v === "string" && v);
  return value ?? (Object.keys(args).length ? JSON.stringify(args) : "");
}

const MARK = [["completed", "✓"], ["in_progress", "▶"], ["pending", "○"], ["awaiting_user", "等你 "], ["cancelled", "✗"], ["", "改 "]];

/** 「✓2 ▶1 ○1」。合并模式下没带状态的只是改内容，不是新加的。 */
export function todos({ todos: list = [], merge = true }) {
  const n = {};
  for (const t of list) n[t.status ?? (merge ? "" : "pending")] = (n[t.status ?? (merge ? "" : "pending")] ?? 0) + 1;
  return MARK.filter(([s]) => n[s]).map(([s, mark]) => mark + n[s]).join("  ");
}

export const STATUS = { failed: "失败", denied: "被拒", cancelled: "停了", writing: "在写", running: "在跑" };
export const isBad = (rec) => rec.kind === "tool" && (rec.status === "failed" || rec.status === "denied");
