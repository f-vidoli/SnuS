const $ = (id) => document.getElementById(id);
const el = (tag, props = {}, ...children) => {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children);
  return node;
};
const say = (text) => { $("message").textContent = text || ""; };

async function api(path, body, method) {
  const response = await fetch("/api" + path, {
    method: method || (body ? "POST" : "GET"),
    headers: body ? { "Content-Type": "application/json" } : {},
    body: body && JSON.stringify(body),
  });
  const data = await response.json().catch(() => ({ error: response.statusText }));
  if (!response.ok) throw new Error(data.error || "request failed");
  return data;
}
const run = (work) => async (event) => {
  event?.preventDefault();
  say("");
  try { await work(event); } catch (error) { say(error.message); }
};

// Replace (never append to) the content of a result box.
function show(box, value) {
  let out = value?.output ?? value;
  if (out?.mode === "output-dependent") out = out.outputs?.site ?? {};
  out = out?.abstract ?? out;
  if (out?.html !== undefined) box.innerHTML = out.html;   // modules are trusted
  else if (out?.title || out?.body) box.replaceChildren(el("h4", { textContent: out.title || "" }), el("p", { textContent: out.body || "" }));
  else box.textContent = typeof out === "string" ? out : out?.reply ?? JSON.stringify(out, null, 2) ?? "Done.";
}

let subscribed = new Set();

function post(item) {
  const body = el("div");
  show(body, item.format === "html" ? { html: item.body } : item.body);
  return el("article", { className: "card" }, el("small", { textContent: item.module }), el("h3", { textContent: item.title }), body);
}
function fill(id, items, empty) {
  $(id).replaceChildren(...items.map(post));
  if (!items.length) $(id).textContent = empty;
}
async function loadWidgets() {
  const { widgets } = await api("/widgets");
  $("widget-area").hidden = !widgets.length;
  $("widgets").replaceChildren(...widgets.map((widget) => {
    const body = el("div");
    show(body, { html: widget.html });
    return el("article", { className: "card" }, el("h3", { textContent: widget.title }), body);
  }));
}

async function loadFeed() {
  await loadWidgets();
  const feed = await api("/feed");
  fill("mine", feed.personalized, "Subscribe to modules to see their posts here.");
  fill("feed", feed.public, "Nothing yet.");
}

function toggle(name) {
  const button = el("button", { className: "ghost" });
  const label = () => { button.textContent = subscribed.has(name) ? "Unsubscribe" : "Subscribe"; };
  button.onclick = run(async () => {
    const on = subscribed.has(name);
    await api(`/subscriptions/${name}`, null, on ? "DELETE" : "POST");
    subscribed[on ? "delete" : "add"](name);
    label();                       // only this button changes, so results stay on screen
    await loadFeed();
  });
  label();
  return button;
}

async function loadAccount() {
  const [{ linked }, { subscriptions }] = await Promise.all([api("/link"), api("/subscriptions")]);
  $("linked").textContent = linked ? "Linked to your Telegram." : "Not linked.";
  $("unlink").hidden = !linked;
  $("subs").replaceChildren(...subscriptions.map((m) => el("p", { textContent: m.name })));
  if (!subscriptions.length) $("subs").textContent = "None yet.";
}

let allModules = [];

// A module's own page lists its commands.
function showModule(name) {
  const module = allModules.find((m) => m.name === name);
  if (!module) return false;
  $("module-title").textContent = module.name;
  $("commands").replaceChildren(...module.ui.actions.map((action) =>
    el("article", { className: "card" }, el("h3", { textContent: action.label }), el("p", { textContent: action.description }), actionForm(module, action))));
  return true;
}

// Pages are #home, #modules, #module/NAME and #account.
function route() {
  const wanted = location.hash.slice(1);
  let page = ["home", "modules", "account"].includes(wanted) ? wanted : "home";
  if (wanted.startsWith("module/")) page = showModule(wanted.slice(7)) ? "module" : "modules";
  for (const node of document.querySelectorAll("[data-page]")) node.hidden = node.dataset.page !== page;
  for (const a of $("nav").children) a.toggleAttribute("aria-current", a.hash === "#" + (page === "module" ? "modules" : page));
  say("");
  if (!$("app").hidden) run(page === "account" ? loadAccount : loadFeed)();
}
window.addEventListener("hashchange", route);

// Show a reply; if the module asks something, add an answer box and keep going.
async function converse(module, box, response) {
  const question = response.data?.ask;
  if (!question) {
    show(box, response.data);
    return loadFeed();
  }
  const input = el("input", { placeholder: "Your answer" });
  const send = el("button", { type: "button", textContent: "Send" });
  const submit = run(async () => converse(module, box, await api(`/modules/${module.name}/answer`, { text: input.value })));
  send.onclick = submit;
  input.onkeydown = (event) => { if (event.key === "Enter") submit(event); };
  box.replaceChildren(el("p", { textContent: question }), input, send);
  input.focus();
}

function actionForm(module, action) {
  const inputs = action.fields.map((field) => {
    const input = field.type === "boolean"
      ? el("select", {}, el("option", { value: "", textContent: "—" }), el("option", { textContent: "true" }), el("option", { textContent: "false" }))
      : el("input", { type: ["integer", "number"].includes(field.type) ? "number" : "text", step: field.type === "number" ? "any" : "1", required: field.required });
    input.name = field.name;
    return el("label", {}, field.label, input);
  });
  const result = el("div", { className: "result" });
  const form = el("form", {}, ...inputs, el("button", { textContent: action.label }), result);
  form.onsubmit = run(async () => {
    const args = Object.fromEntries(new FormData(form));
    await converse(module, result, await api(`/modules/${module.name}/call`, { function: action.function, args }));
  });
  return form;
}

async function loadModules() {
  const [{ modules }, { subscriptions }] = await Promise.all([api("/modules"), api("/subscriptions")]);
  allModules = modules;
  subscribed = new Set(subscriptions.map((m) => m.name));
  $("modules").replaceChildren(...modules.filter((m) => m.page || m.ui.actions.length).map((module) => {
    const title = module.ui.actions.length ? el("a", { href: `#module/${module.name}`, textContent: module.name }) : module.name;
    const card = el("article", { className: "card" }, el("h3", {}, title), el("p", { textContent: module.description }));
    const actions = el("div", { className: "actions" }, toggle(module.name));
    if (module.page) actions.append(el("a", { href: `/outputs/${module.name}/`, textContent: "Open page" }));
    card.append(actions);
    return card;
  }));
}

async function start() {
  const me = await api("/me").catch(() => null);
  $("login").hidden = !!me;
  $("app").hidden = $("nav").hidden = !me;
  if (!me) return;
  const admin = me.scopes.includes("admin");
  $("name").textContent = me.username;
  $("role").textContent = admin ? "Admin" : "Member";
  $("install").hidden = !admin;
  await loadModules();
  route();
}

$("logout").onclick = run(async () => { await api("/logout", {}); location.hash = ""; await start(); });
$("unlink").onclick = run(async () => { await api("/link", null, "DELETE"); await loadAccount(); });
$("password").onsubmit = run(async () => {
  await api("/password", Object.fromEntries(new FormData($("password"))));
  $("password").reset();
  say("Password changed.");
});

$("login").onsubmit = run(async (event) => {
  const action = event.submitter?.value || "login";
  await api("/" + action, Object.fromEntries(new FormData($("login"))));
  $("login").reset();
  await start();
});
// navigator.clipboard only exists on https or localhost; the fallback covers http on a local network.
async function copy(text) {
  try { return await navigator.clipboard.writeText(text); } catch {}
  const area = el("textarea", { value: text });
  document.body.append(area);
  area.select();
  const done = document.execCommand("copy");
  area.remove();
  if (!done) throw new Error("Could not copy. Check the browser's clipboard permission.");
}
$("link").onclick = run(async () => {
  const { code } = await api("/link/code", {});
  await copy(`/link ${code}`);
  $("link").textContent = "Copied ✓";
  setTimeout(() => { $("link").textContent = "Copy link command"; }, 2000);
  say("Paste it into the bot chat within 10 minutes.");
  setTimeout(() => say(""), 4000);
});
$("install").onsubmit = run(async () => {
  const form = $("install");
  const { name } = await api("/modules/install", { url: form.url.value, replace: form.replace.checked });
  form.reset();
  await loadModules();
  say(`Installed ${name}.`);
});
setInterval(() => { if (!$("app").hidden) loadFeed().catch(() => {}); }, 15000);

// look.json: name, colors, radius, font, footer, language
fetch("/look.json", { cache: "no-cache" }).then((r) => r.json()).then((look) => {
  const root = document.documentElement;
  root.lang = look.language || "en";
  for (const [name, value] of Object.entries(look.colors || {})) root.style.setProperty(`--${name}`, value);
  if (look.radius) root.style.setProperty("--radius", look.radius);
  if (look.font) root.style.setProperty("--font", look.font);
  document.title = look.name || document.title;
  $("brand").textContent = look.name || "SnuS";
  document.querySelector("footer").textContent = look.footer || "";
}).catch(() => {});
run(start)();
