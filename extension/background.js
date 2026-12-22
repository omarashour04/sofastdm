const APP = "http://127.0.0.1:47616";
const MIN_SIZE = 1024 * 1024; // Small files finish before a hand-off would pay off.

async function call(path, body = {}, wait = 40000) {
  const r = await fetch(APP + path, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-Fast-DM": "1" },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(wait),
  });
  return r.json();
}

async function enabled() {
  return (await chrome.storage.local.get({ on: true })).on;
}

async function handOff(url, extra) {
  // The site's own cookies, so files behind a login work. They go only to the app on this computer.
  const cookies = /^magnet:/i.test(url) ? [] : await chrome.cookies.getAll({ url });
  return call("/add", {
    url,
    cookies: cookies.map((c) => `${c.name}=${c.value}`).join("; "),
    userAgent: navigator.userAgent,
    ...extra,
  });
}

// Chrome waits for suggest() before naming the file, which gives the app time to check the
// link. Chrome's copy is cancelled only after the app has the download; otherwise it goes on as usual.
chrome.downloads.onDeterminingFilename.addListener((item, suggest) => {
  const url = item.finalUrl || item.url;
  const small = item.totalBytes > 0 && item.totalBytes < MIN_SIZE;
  if (!/^https?:/.test(url) || small || item.incognito || item.byExtensionId) return;
  (async () => {
    let taken = false;
    try {
      if (await enabled()) {
        await call("/ping", {}, 1500);
        const r = await handOff(url, { filename: item.filename, referrer: item.referrer, size: item.totalBytes });
        taken = r.ok;
      }
    } catch {
      // The app isn't running: leave the download to Chrome.
    }
    if (taken) {
      await chrome.downloads.cancel(item.id).catch(() => {});
      await chrome.downloads.erase({ id: item.id }).catch(() => {});
    }
    suggest();
  })();
  return true;
});

// Videos each tab has loaded, so the popup can offer them. Kept only until the browser closes.
const STREAM = /mpegurl|dash\+xml/i, FILE = /^video\/(mp4|webm|quicktime|x-m4v)/i;
let turn = Promise.resolve(); // One change at a time, or two videos at once could lose one
function change(tab, edit) {
  const key = `tab${tab}`;
  turn = turn.then(async () => {
    const old = (await chrome.storage.session.get(key))[key] || [];
    const list = edit(old);
    if (list === old) return;
    await chrome.storage.session.set({ [key]: list });
    await chrome.action.setBadgeBackgroundColor({ tabId: tab, color: "#0f8f86" });
    await chrome.action.setBadgeText({ tabId: tab, text: list.length ? "▶" : "" });
  }).catch(() => {}); // The tab may be gone
}
chrome.webRequest.onResponseStarted.addListener((d) => {
  if (d.tabId < 0 || d.statusCode >= 400) return;
  const head = (n) => d.responseHeaders?.find((h) => h.name.toLowerCase() === n)?.value || "";
  const path = new URL(d.url).pathname, type = head("content-type");
  let kind;
  if (STREAM.test(type) || /\.(m3u8|mpd)$/i.test(path)) kind = "stream";
  // A page fetches the pieces of a stream itself; only the player asks for a whole file.
  else if (d.type === "media" && (FILE.test(type) || /\.(mp4|webm|m4v|mov)$/i.test(path))) kind = "file";
  else return;
  const size = Number(head("content-range").split("/")[1] || head("content-length")) || 0;
  if (kind === "file" && size && size < 300 * 1024) return; // Tiny looping previews
  const found = { kind, url: d.url, size, type, referrer: d.documentUrl || (d.initiator ? d.initiator + "/" : "") };
  change(d.tabId, (l) => (l.some((v) => v.url === d.url) ? l : [found, ...l].slice(0, 12)));
}, { urls: ["http://*/*", "https://*/*"], types: ["media", "xmlhttprequest", "other"] }, ["responseHeaders"]);
chrome.webRequest.onBeforeRequest.addListener((d) => { change(d.tabId, (l) => (l.length ? [] : l)); },
  { urls: ["http://*/*", "https://*/*"], types: ["main_frame"] });
chrome.tabs.onRemoved.addListener((id) => chrome.storage.session.remove(`tab${id}`));

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({ id: "link", title: "Download with sofastdm", contexts: ["link", "image", "video", "audio"], targetUrlPatterns: ["http://*/*", "https://*/*", "magnet:*"] });
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  const url = info.linkUrl || info.srcUrl;
  let problem = "";
  try {
    const r = await handOff(url, { referrer: info.pageUrl });
    if (!r.ok) problem = r.error;
  } catch {
    problem = "Open the sofastdm app, then try again.";
  }
  await chrome.action.setBadgeBackgroundColor({ color: problem ? "#b92d26" : "#1a7a50" });
  await chrome.action.setBadgeText({ text: problem ? "!" : "+1" });
  await chrome.action.setTitle({ title: problem || "sofastdm" });
  setTimeout(() => chrome.action.setBadgeText({ text: "" }), 5000);
});
