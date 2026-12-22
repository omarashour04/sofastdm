const $ = (id) => document.getElementById(id);
const post = (path, body = {}, wait = 1500) => fetch("http://127.0.0.1:47616" + path, {
  method: "POST", headers: { "Content-Type": "application/json", "X-Fast-DM": "1" }, body: JSON.stringify(body), signal: AbortSignal.timeout(wait),
}).then((r) => r.json());

chrome.storage.local.get({ on: true }).then(({ on }) => { $("on").checked = on; });
$("on").onchange = () => chrome.storage.local.set({ on: $("on").checked });
$("show").onclick = () => post("/show").then(() => close());

// The site's own login and address go along, so videos behind a login work. Only to the app on this computer.
async function request(v) {
  const cookies = await chrome.cookies.getAll({ url: v.url });
  return { url: v.url, cookies: cookies.map((c) => `${c.name}=${c.value}`).join("; "), userAgent: navigator.userAgent, referrer: v.referrer };
}
function megabytes(n) {
  if (!n) return "";
  const mb = n / 1048576;
  return mb >= 1000 ? `${(mb / 1024).toFixed(1)} GB` : `${mb >= 10 ? Math.round(mb) : mb.toFixed(1)} MB`;
}
const clock = (s) => {
  s = Math.round(s);
  const two = (n) => String(n).padStart(2, "0");
  return s >= 3600 ? `${Math.floor(s / 3600)}:${two(Math.floor(s / 60) % 60)}:${two(s % 60)}` : `${Math.floor(s / 60)}:${two(s % 60)}`;
};
// Length and height of a plain video file, read from its first bytes. Empty if the site refuses.
function measure(url) {
  return new Promise((done) => {
    const v = document.createElement("video");
    const end = (r) => { v.removeAttribute("src"); v.load(); done(r); };
    const timer = setTimeout(() => end({}), 5000);
    v.preload = "metadata";
    v.muted = true;
    v.onloadedmetadata = () => { clearTimeout(timer); end({ secs: Number.isFinite(v.duration) ? v.duration : 0, height: Math.min(v.videoWidth, v.videoHeight) }); };
    v.onerror = () => { clearTimeout(timer); end({}); };
    v.src = url;
  });
}
function row(title, choices, download, secs) {
  const li = document.createElement("li"), name = document.createElement("div"), line = document.createElement("div"), go = document.createElement("button");
  name.className = "name";
  name.textContent = title;
  const length = document.createElement("div");
  length.className = "length";
  length.textContent = !secs ? "Length unknown" : secs < 60 ? `Short clip, ${clock(secs)}` : clock(secs);
  length.classList.toggle("short", !!secs && secs < 60);
  line.className = "row";
  let pick;
  if (choices.length > 1) {
    pick = document.createElement("select");
    pick.setAttribute("aria-label", `Quality of ${title}`);
    pick.append(...choices.map((c, i) => new Option(c.size ? `${c.label}, ~${megabytes(c.size)}` : c.label, i)));
  } else {
    pick = document.createElement("span");
    pick.className = "one";
    pick.textContent = [choices[0].label, megabytes(choices[0].size)].filter(Boolean).join(", ");
  }
  go.textContent = "Download video";
  go.onclick = async () => {
    go.disabled = true;
    go.textContent = "Adding";
    const r = await download(choices[pick.value || 0]).catch(() => ({ error: "The sofastdm app stopped answering." }));
    go.textContent = r.ok ? "Added" : "Try again";
    go.disabled = !!r.ok;
    if (!r.ok) name.textContent = r.error;
  };
  line.append(pick, go);
  li.append(name, length, line);
  $("list").append(li);
}

async function showVideos() {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  if (!tab || !/^https?:/.test(tab.url || "")) return;
  $("videos").hidden = false;
  const say = (t) => { $("none").textContent = t; $("none").hidden = !t; };
  if (/(^|\.)(youtube\.com|youtu\.be)$/.test(new URL(tab.url).hostname)) {
    return say("YouTube doesn't let other apps download its videos, so sofastdm can't save this one.");
  }
  const key = `tab${tab.id}`, found = (await chrome.storage.session.get(key))[key] || [];
  if (!found.length) return say("None found yet. Start the video, then open this again. If it was already playing, reload the page first.");
  const title = (tab.title || "video").replace(/^\(\d+\)\s*/, "").replace(/[/\\]/g, "-").slice(0, 120);
  const looks = await Promise.all(found.map(async (v) => {
    const req = await request(v);
    if (v.kind === "file") {
      const m = await measure(v.url);
      return { v, req, secs: m.secs, choices: [{ label: m.height ? `${m.height}p` : "Original quality", size: v.size }] };
    }
    const r = await post("/look", req, 30000).catch(() => ({ error: "The sofastdm app didn't answer in time." }));
    return { v, req, secs: r.choices?.[0]?.secs, choices: r.choices || [], error: r.error };
  }));
  // A player also loads the list for the quality it is showing; that one is already among the choices.
  const inside = new Set(looks.flatMap((l) => l.choices.flatMap((c) => (c.url === l.v.url ? [] : [c.url, c.audio]))));
  const good = looks.filter((l) => l.choices.length && !inside.has(l.v.url))
    .sort((a, b) => (b.secs || 0) - (a.secs || 0) || (b.v.size || 0) - (a.v.size || 0)); // The real video is usually the longest
  good.forEach((l, i) => {
    const name = good.length > 1 ? `${title} (${i + 1})` : title;
    row(name, l.choices, async (c) => {
      // Asked again for the chosen quality, which may be on another server with its own login.
      if (l.v.kind === "stream") return post("/video", { ...(await request({ ...l.v, url: c.url })), audio: c.audio, filename: name }, 5000);
      const ext = /webm/i.test(l.v.type) || /\.webm$/i.test(new URL(l.v.url).pathname) ? "webm" : /quicktime/i.test(l.v.type) ? "mov" : "mp4";
      return post("/add", { ...l.req, filename: `${name}.${ext}` }, 40000);
    }, l.secs);
  });
  say(good.length && good.every((l) => l.secs && l.secs < 60) ? "Only short clips so far. If you want a longer video, start it, then open this again." : good.length ? "" : looks.find((l) => l.error)?.error || "None found that can be saved.");
}

post("/ping").then((r) => {
  if (!r.ok) throw 0;
  $("status").textContent = r.active ? `Connected. ${r.active} downloading now.` : "Connected to sofastdm.";
  $("show").hidden = false;
  return showVideos();
}).catch(() => {
  $("status").textContent = "The sofastdm app isn't running, so Chrome is downloading files itself. Open the app to use it.";
});
