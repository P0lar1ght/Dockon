// window.dock 是桌面端放进来的，不用引 SDK。
import { card } from "./card.js";

const $ = (id) => document.getElementById(id);

function render({ envs, last }) {
  $("envs").replaceChildren(...envs.map((env) => card(env, restart)));
  $("last").textContent = last;
}

async function restart(env, button) {
  button.disabled = true;
  try {
    await dock.app.call("restart", { env });
  } catch (e) {
    // 插件里 throw 的原话就是 e.message。
    $("last").textContent = e.message;
    button.disabled = false;
  }
}

// AI 重启的，插件会推过来。
dock.app.on("board", render);
// 打开时取一次；断线重连后再取一次。
dock.onConnect(async () => render(await dock.app.call("board")));
