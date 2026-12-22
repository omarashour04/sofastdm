const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const rows = new Map();
let settings, autostart = false, last = [];

const UNITS = ["B", "KB", "MB", "GB", "TB"];
function size(n) {
  let u = 0;
  while (n >= 1000 && u < 4) { n /= 1024; u++; }
  return [n >= 100 || u < 2 ? Math.round(n) : n.toFixed(1), UNITS[u]];
}
const bytes = (n) => size(n).join(" ");
function duration(s) {
  if (s < 60) return `${Math.ceil(s)} sec`;
  if (s < 3600) return `${Math.floor(s / 60)} min ${Math.round(s % 60)} sec`;
  return `${Math.floor(s / 3600)} hr ${Math.round((s % 3600) / 60)} min`;
}
function notice(text) {
  $("notice").textContent = text || "";
  $("notice").hidden = !text;
}
async function call(cmd, args) {
  try {
    const r = await invoke(cmd, args);
    refresh();
    return r;
  } catch (e) {
    notice(String(e));
  }
}

// Adding links
const links = () => [...new Set($("links").value.match(/(?:https?:\/\/|magnet:\?)[^\s"'<>]+/gi) || [])];
function onInput() {
  const n = links().length, box = $("links");
  $("go").disabled = n === 0;
  $("go").textContent = n > 1 ? `Download ${n} files` : "Download";
  box.style.height = "auto";
  box.style.height = box.scrollHeight + 4 + "px";
}
$("links").addEventListener("input", onInput);
$("links").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); $("add").requestSubmit(); }
});
$("later").addEventListener("change", () => {
  const on = $("later").checked;
  $("when").hidden = !on;
  if (on && !$("when").value) {
    const d = new Date(Date.now() + 3600e3);
    d.setMinutes(d.getMinutes() - d.getTimezoneOffset());
    $("when").value = d.toISOString().slice(0, 16);
  }
});
$("add").addEventListener("submit", async (e) => {
  e.preventDefault();
  const urls = links();
  if (!urls.length) return;
  let startAt = null;
  if ($("later").checked) {
    startAt = Math.floor(new Date($("when").value).getTime() / 1000);
    if (!(startAt * 1000 > Date.now())) return notice("Choose a start time in the future.");
  }
  const r = await call("add", { urls, startAt });
  if (!r) return;
  notice(r.errors.join("\n"));
  $("links").value = "";
  localStorage.removeItem("links");
  $("later").checked = false;
  $("when").hidden = true;
  onInput();
});

$("torrentFile").onclick = () => { notice(""); call("pick_torrent"); };

// Numbers in the logo's pixels: each row is a 5-bit pattern
const GLYPHS = {
  0: [14, 17, 17, 17, 17, 17, 14], 1: [4, 12, 4, 4, 4, 4, 14], 2: [14, 17, 1, 6, 8, 16, 31], 3: [30, 1, 1, 14, 1, 1, 30],
  4: [2, 6, 10, 18, 31, 2, 2], 5: [31, 16, 30, 1, 1, 17, 14], 6: [14, 16, 16, 30, 17, 17, 14], 7: [31, 1, 2, 4, 8, 8, 8],
  8: [14, 17, 17, 14, 17, 17, 14], 9: [14, 17, 17, 15, 1, 1, 14], "%": [24, 25, 2, 4, 8, 19, 3], ".": [0, 0, 0, 0, 0, 0, 1],
};
function digits(el, text, px) {
  if (el.dataset.text === text) return;
  el.dataset.text = text;
  let d = "", x = 0;
  for (const ch of text) {
    const narrow = ch === ".";
    GLYPHS[ch].forEach((row, y) => {
      for (let b = 0; b < 5; b++) if (row & (16 >> b)) d += `M${x + b - (narrow ? 4 : 0)} ${y}h1v1h-1z`;
    });
    x += narrow ? 2 : 6;
  }
  const NS = "http://www.w3.org/2000/svg", svg = document.createElementNS(NS, "svg"), path = document.createElementNS(NS, "path");
  const attrs = { class: "digits", viewBox: `0 0 ${Math.max(x - 1, 1)} 7`, width: Math.max(x - 1, 1) * px, height: 7 * px, role: "img", "aria-label": text, "shape-rendering": "crispEdges", fill: "currentColor" };
  for (const k in attrs) svg.setAttribute(k, attrs[k]);
  path.setAttribute("d", d);
  svg.append(path);
  el.replaceChildren(...(text ? [svg] : []));
}

// The file map: the whole file from left to right in blocks, each connection filling its own stretch
function draw(canvas, v) {
  const css = getComputedStyle(document.documentElement), c = (n) => css.getPropertyValue(n).trim();
  const dpr = devicePixelRatio || 1, w = Math.round(canvas.clientWidth * dpr), h = Math.round(18 * dpr);
  if (!w) return;
  if (canvas.width !== w) canvas.width = w;
  if (canvas.height !== h) canvas.height = h;
  const g = canvas.getContext("2d");
  g.clearRect(0, 0, w, h);
  const step = Math.round(8 * dpr), gap = Math.round(2 * dpr), n = Math.floor((w + gap) / step);
  const total = v.total || 0, per = total / n, full = new Float64Array(n), heads = new Set();
  const segs = v.segs.length ? v.segs : [[0, total, v.received, v.state === "running"]];
  if (total) for (const [s, end, at, active] of segs) {
    for (let k = Math.floor(s / per); k < n && k * per < at; k++) full[k] += Math.min(at, (k + 1) * per) - Math.max(s, k * per);
    if (v.state === "running" && active && at < end) heads.add(Math.min(n - 1, Math.floor(at / per)));
  }
  const track = c("--track"), fill = c("--fill"), head = c("--head");
  for (let k = 0; k < n; k++) {
    g.fillStyle = heads.has(k) ? head : total && full[k] >= per * 0.5 ? fill : track;
    g.fillRect(k * step, 0, step - gap, h);
  }
}

function info(v) {
  const got = v.total ? `${bytes(v.received)} of ${bytes(v.total)}` : bytes(v.received);
  switch (v.state) {
    case "running": {
      if (!v.conns && !v.speed) return v.received && v.received === v.total ? "Finishing" : "Connecting";
      let t = `${got} at ${bytes(v.speed)}/s`;
      if (v.torrent && !v.total) return "Looking for people who share this torrent";
      if (v.torrent && !v.conns && v.received < v.total) return `${got}, looking for people who share it`;
      if (v.total && v.speed > 1024) t += `, ${duration((v.total - v.received) / v.speed)} left`;
      return t + (v.torrent ? `, from ${v.conns} ${v.conns === 1 ? "person" : "people"}` : v.conns > 1 ? `, ${v.conns} connections` : v.resumable ? "" : ", this server allows one connection");
    }
    case "queued":
      if (v.start_at) return `Starts ${new Date(v.start_at * 1000).toLocaleString([], { weekday: "short", hour: "numeric", minute: "2-digit", day: "numeric", month: "short" })}`;
      return v.received ? `Waiting for its turn, ${got}` : "Waiting for its turn";
    case "paused":
      return v.received && !v.resumable ? "Paused. This server can't resume, so it will start over." : `Paused, ${got}`;
    case "failed": return v.error;
    case "done": return bytes(v.total ?? v.received);
  }
}

const ACTIONS = {
  running: [["Pause", "pause"], ["Remove", "remove"]],
  queued: [["Pause", "pause"], ["Remove", "remove"]],
  scheduled: [["Start now", "resume"], ["Remove", "remove"]],
  paused: [["Resume", "resume"], ["Remove", "remove"]],
  failed: [["Try again", "resume"], ["Remove", "remove"]],
  folder: [["Open folder", "open_file"], ["Delete files", "delete_file"], ["Remove from list", "remove"]],
  done: [["Open", "open_file"], ["Show in folder", "show_in_folder"], ["Send to phone", "send_to_phone"], ["Delete file", "delete_file"], ["Remove from list", "remove"]],
};
async function sure(title, text, yes) {
  $("confirmTitle").textContent = title;
  $("confirmText").textContent = text;
  $("confirmYes").textContent = yes;
  $("confirm").returnValue = "no";
  $("confirm").showModal();
  await new Promise((r) => $("confirm").addEventListener("close", r, { once: true }));
  return $("confirm").returnValue === "yes";
}
async function sendToPhone(v) {
  const r = await call("send_to_phone", { id: v.id });
  if (!r) return;
  const n = r.qr.length, NS = "http://www.w3.org/2000/svg", svg = document.createElementNS(NS, "svg"), path = document.createElementNS(NS, "path");
  const attrs = { viewBox: `-2 -2 ${n + 4} ${n + 4}`, role: "img", "aria-label": `QR code for ${r.url}`, "shape-rendering": "crispEdges" };
  for (const k in attrs) svg.setAttribute(k, attrs[k]);
  path.setAttribute("d", r.qr.map((row, y) => [...row].map((c, x) => (c === "1" ? `M${x} ${y}h1v1h-1z` : "")).join("")).join(""));
  svg.append(path);
  $("qr").replaceChildren(svg);
  $("phoneName").textContent = v.name;
  $("phoneState").textContent = "";
  $("phoneStop").hidden = true;
  $("phoneStop").onclick = () => invoke("stop_sending", { code: r.code });
  $("phone").showModal();
  const timer = setInterval(async () => {
    if (!$("phone").open) return clearInterval(timer);
    const p = await invoke("phone_progress", { code: r.code });
    $("phoneStop").hidden = !p || p.stopped || !(p.active || (p.sent && p.sent < p.total));
    $("phoneState").textContent = p?.stopped ? "Sending stopped, and the link is off." : !p ? "This code has expired. Close this and press Send to phone again."
      : p.sent && p.sent === p.total && !p.active ? "Sent to your phone."
      : p.sent ? `Sending, ${Math.floor((p.sent / p.total) * 100)}%` : "";
  }, 500);
}
async function act(cmd, id) {
  const v = last.find((x) => x.id === id);
  if (cmd === "send_to_phone") {
    notice("");
    return sendToPhone(v);
  }
  if (cmd === "remove" && v && v.state !== "done" && v.received > 0) {
    if (!(await sure("Remove this download?", `${v.name} is not finished. The ${bytes(v.received)} downloaded so far will be deleted.`, "Remove"))) return;
  }
  if (cmd === "delete_file" && !(await sure("Delete this file?", `${v.name} goes to the Recycle Bin and leaves this list.`, "Delete file"))) return;
  notice("");
  await call(cmd, { id });
}

function paint(v, parent) {
  let el = rows.get(v.id);
  if (!el) {
    el = $("item").content.firstElementChild.cloneNode(true);
    rows.set(v.id, el);
  }
  if (el.parentNode !== parent) parent === $("done") ? parent.prepend(el) : parent.append(el);
  const q = (s) => el.querySelector(s);
  const set = (n, t) => { if (n.textContent !== t) n.textContent = t; };
  set(q(".name"), v.name);
  q(".name").title = v.url;
  const pct = v.total ? Math.floor((v.received / v.total) * 100) + "%" : "";
  digits(q(".pct"), pct, 3);
  set(q(".info"), info(v) || "");
  q(".info").classList.toggle("error", v.state === "failed");
  const kind = v.state === "queued" && v.start_at ? "scheduled" : v.folder ? "folder" : v.state;
  if (el.dataset.kind !== kind) {
    el.dataset.kind = kind;
    q(".actions").replaceChildren(...ACTIONS[kind].map(([label, cmd]) => {
      const b = document.createElement("button");
      b.className = "quiet";
      b.textContent = label;
      b.setAttribute("aria-label", `${label}: ${v.name}`);
      b.onclick = () => act(cmd, v.id);
      return b;
    }));
  }
  if (v.state !== "done") {
    q(".map").setAttribute("aria-label", pct ? `${pct} downloaded` : "Size unknown");
    draw(q(".map"), v);
  }
}

let busy = false;
async function refresh() {
  if (busy) return;
  busy = true;
  try {
    last = await invoke("snapshot");
    const ids = new Set(last.map((v) => v.id));
    for (const [id, el] of rows) if (!ids.has(id)) { el.remove(); rows.delete(id); }
    for (const v of last) paint(v, v.state === "done" ? $("done") : $("live"));
    const [n, u] = size(last.reduce((s, v) => s + v.speed, 0));
    digits($("speed"), String(n), 4);
    $("unit").textContent = u + "/s";
    $("finished").hidden = !last.some((v) => v.state === "done");
    $("empty").hidden = last.length > 0;
    $("pauseAll").disabled = !last.some((v) => v.state === "running" || v.state === "queued");
    $("resumeAll").disabled = !last.some((v) => v.state === "paused" || v.state === "failed");
  } finally {
    busy = false;
  }
}

// Settings
const LIMITS = [0, 256, 512, 1024, 2048, 5120, 10240, 25600];
function fillLimit() {
  const all = [...new Set([...LIMITS, settings.limit_kb])].sort((a, b) => a - b);
  $("limit").replaceChildren(...all.map((k) => new Option(k ? bytes(k * 1024) + "/s" : "None", k, false, k === settings.limit_kb)));
}
async function loadSettings() {
  const r = await invoke("get_settings");
  settings = r.settings;
  autostart = r.autostart;
  fillLimit();
  if (r.bridge_error) notice(`Chrome downloads can't reach sofastdm. ${r.bridge_error}`);
}
$("limit").onchange = async () => {
  settings.limit_kb = Number($("limit").value);
  await call("set_settings", { settings, autostart });
};
$("openSettings").onclick = () => {
  $("dir").value = settings.dir;
  $("sort").checked = settings.sort;
  $("maxActive").value = settings.max_active;
  $("conns").value = settings.conns;
  $("autoConns").checked = settings.auto_conns;
  $("conns").disabled = settings.auto_conns;
  $("popup").checked = settings.popup;
  $("notify").checked = settings.notify;
  $("checkUpdates").checked = settings.check_updates;
  $("limitKb").value = settings.limit_kb;
  $("uploadKb").value = settings.upload_kb;
  $("autostart").checked = autostart;
  $("settingsError").hidden = true;
  $("settings").showModal();
};
invoke("version").then((v) => { $("version").textContent = `sofastdm ${v}`; });
$("ai").ontoggle = async () => {
  if ($("ai").open) $("aiText").value = await invoke("ai_setup");
};
const copies = (button, box) => {
  $(button).onclick = () => {
    $(box).select();
    document.execCommand("copy");
    $(button).textContent = "Copied";
    setTimeout(() => { $(button).textContent = "Copy"; }, 2000);
  };
};
copies("aiCopy", "aiText");
copies("logCopy", "logText");
$("autoConns").onchange = () => { $("conns").disabled = $("autoConns").checked; };

// Logs
async function showLog() {
  const box = $("logText"), t = await invoke("log_text");
  if (box.value === t) return;
  const end = box.scrollTop + box.clientHeight >= box.scrollHeight - 30;
  box.value = t || "Nothing yet.";
  if (end) box.scrollTop = box.scrollHeight;
}
$("openLogs").onclick = async () => {
  $("logs").showModal();
  await showLog();
  $("logText").scrollTop = $("logText").scrollHeight;
  const timer = setInterval(() => ($("logs").open ? showLog() : clearInterval(timer)), 1000);
};
$("logFolder").onclick = () => call("open_logs");

// New versions
async function checkUpdate() {
  const v = await invoke("check_update");
  $("update").hidden = !v;
  if (v) $("updateText").textContent = `sofastdm ${v} is out. Running downloads continue after the update.`;
}
$("updateGo").onclick = async () => {
  $("updateGo").disabled = true;
  $("updateGo").textContent = "Downloading";
  await call("install_update");
  $("updateGo").disabled = false;
  $("updateGo").textContent = "Update";
};
setInterval(checkUpdate, 24 * 3600e3);
$("pick").onclick = async () => {
  const p = await invoke("pick_folder", { current: $("dir").value });
  if (p) $("dir").value = p;
};
$("saveSettings").onclick = async (e) => {
  e.preventDefault();
  if (!$("settings").querySelector("form").reportValidity()) return;
  const next = {
    ...settings, upload_kb: $("uploadKb").valueAsNumber || 0, auto_conns: $("autoConns").checked, popup: $("popup").checked, notify: $("notify").checked, check_updates: $("checkUpdates").checked,
    dir: $("dir").value, sort: $("sort").checked,
    max_active: $("maxActive").valueAsNumber || 3, conns: $("conns").valueAsNumber || 16, limit_kb: $("limitKb").valueAsNumber || 0,
  };
  try {
    await invoke("set_settings", { settings: next, autostart: $("autostart").checked });
    await loadSettings();
    $("settings").close();
  } catch (err) {
    $("settingsError").textContent = String(err);
    $("settingsError").hidden = false;
  }
};
$("pauseAll").onclick = () => call("pause_all");
$("resumeAll").onclick = () => call("resume_all");
$("clear").onclick = () => call("clear_done");

loadSettings();
checkUpdate();
// Repaints when something changes, and not at all while hidden
(async () => {
  let seen = 0;
  for (;;) {
    if (document.hidden) await new Promise((r) => document.addEventListener("visibilitychange", r, { once: true }));
    await refresh().catch(() => {});
    seen = await invoke("changed", { seen }).catch(() => 0);
    await new Promise((r) => setTimeout(r, 150));
  }
})();
addEventListener("focus", refresh);
$("links").focus();
// Closing the window drops this page, so what was typed is kept for next time
$("links").value = localStorage.getItem("links") || "";
onInput();
addEventListener("pagehide", () => localStorage.setItem("links", $("links").value));
$("links").addEventListener("input", () => localStorage.setItem("links", $("links").value));
