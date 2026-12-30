const $ = (id) => document.getElementById(id);

/** 调脚本里的函数；没成就把插件给的原因写出来，别让人点了没反应。 */
async function call(name, args) {
  try {
    const result = await dock.app.call(name, args);
    $("error").hidden = true;
    return result;
  } catch (e) {
    $("error").textContent = e.message;
    $("error").hidden = false;
  }
}

// 数据一律用 textContent 放进去，别拼 HTML。
function render(books) {
  if (!books) return;
  $("count").textContent = `${books.length} 本`;
  $("empty").hidden = books.length > 0;
  $("list").replaceChildren(...books.map((book, i) => {
    const row = document.createElement("tr");
    const title = document.createElement("td");
    title.textContent = book.title;
    if (book.done) title.className = "muted";
    const act = document.createElement("td");
    act.className = "end";
    const button = document.createElement("button");
    button.textContent = book.done ? "再读一遍" : "读完了";
    button.onclick = async () => render(await call("toggle", { i }));
    act.append(button);
    row.append(title, act);
    return row;
  }));
}

$("add").onsubmit = async (e) => {
  e.preventDefault();
  const books = await call("add", { title: $("title").value });
  if (books) $("title").value = "";
  render(books);
};
dock.app.on("books", render); // AI 改的会推过来
dock.onConnect(async () => render(await call("list"))); // 打开时、断线重连后各取一次
