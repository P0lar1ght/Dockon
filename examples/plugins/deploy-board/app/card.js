/** 一个环境一张卡。 */
export function card(env, onRestart) {
  const el = document.createElement("section");
  el.dataset.env = env.id;
  el.className = env.running ? "on" : "off";
  const name = document.createElement("h2");
  name.textContent = env.name;
  const state = document.createElement("p");
  state.textContent = `${env.running ? "正常" : "停了"} · ${env.version}`;
  const button = document.createElement("button");
  button.textContent = "重启";
  button.onclick = () => onRestart(env.id, button);
  el.append(name, state, button);
  return el;
}
