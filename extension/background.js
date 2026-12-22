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
  const cookies = await chrome.cookies.getAll({ url });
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

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({ id: "link", title: "Download with sofastdm", contexts: ["link", "image", "video", "audio"] });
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
