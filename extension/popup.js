const $ = (id) => document.getElementById(id);
const post = (path) => fetch("http://127.0.0.1:47616" + path, {
  method: "POST", headers: { "Content-Type": "application/json", "X-Fast-DM": "1" }, body: "{}", signal: AbortSignal.timeout(1500),
}).then((r) => r.json());

chrome.storage.local.get({ on: true }).then(({ on }) => { $("on").checked = on; });
$("on").onchange = () => chrome.storage.local.set({ on: $("on").checked });
$("show").onclick = () => post("/show").then(() => close());
post("/ping").then((r) => {
  if (!r.ok) throw 0;
  $("status").textContent = r.active ? `Connected. ${r.active} downloading now.` : "Connected to sofastdm.";
  $("show").hidden = false;
}).catch(() => {
  $("status").textContent = "The sofastdm app isn't running, so Chrome is downloading files itself. Open the app to use it.";
});
