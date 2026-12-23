"use strict";
// Hands downloads to Demuse on this computer. Nothing goes anywhere else.

const HOST = "demuse";

/** Tells Demuse, and starts it if need be. True once it has taken it. */
async function tell(message) {
  const late = new Promise((_, no) => setTimeout(() => no(new Error("no answer")), 15000));
  try {
    const said = await Promise.race([browser.runtime.sendNativeMessage(HOST, message), late]);
    if (said && said.ok) return true;
    console.warn("Demuse:", said);
  } catch (e) {
    console.warn("Demuse:", e);
  }
  return false;
}

function complain(text) {
  browser.notifications.create("demuse", { type: "basic", iconUrl: "128.png", title: "Can't reach Demuse", message: text });
}

// ── Whether downloads are caught: a click on the icon changes it ─────────────

let catching = true;

function show() {
  browser.browserAction.setBadgeBackgroundColor({ color: "#666" });
  browser.browserAction.setBadgeText({ text: catching ? "" : "off" });
  browser.browserAction.setTitle({ title: catching ? "Downloads go to Demuse. Click to leave them to Firefox" : "Firefox downloads by itself. Click to use Demuse" });
}

const ready = browser.storage.local.get({ catching: true }).then((s) => { catching = s.catching; show(); });
browser.browserAction.onClicked.addListener(() => {
  catching = !catching;
  browser.storage.local.set({ catching });
  show();
});

// ── Downloads ────────────────────────────────────────────────────────────────

/** Every step on the way to a file, by request. */
const ways = new Map();

const field = (all, name) => (all || []).find((h) => h.name.toLowerCase() === name)?.value || "";

browser.webRequest.onSendHeaders.addListener((d) => {
  const steps = ways.get(d.requestId) || [];
  steps.push({ url: d.url, get: d.method === "GET", referer: field(d.requestHeaders, "referer"), agent: field(d.requestHeaders, "user-agent") });
  ways.set(d.requestId, steps);
}, { urls: ["<all_urls>"], types: ["main_frame", "sub_frame"] }, ["requestHeaders"]);

for (const over of ["onCompleted", "onErrorOccurred"]) {
  browser.webRequest[over].addListener((d) => ways.delete(d.requestId), { urls: ["<all_urls>"], types: ["main_frame", "sub_frame"] });
}

/** What Firefox shows or uses itself, out of application/…. */
const OWN = /^application\/((.+\+)?(xml|json)|pdf|(x-)?javascript|ecmascript|ogg|x-xpinstall|http-index-format|x-x509-.+|pkix-.+|(vnd\.apple\.|x-)mpegurl|dash\+xml|signed-exchange)$/;
const player = document.createElement("video");

/** Whether Firefox would download this rather than show it. */
function isFile(d) {
  if (d.statusCode !== 200) return false;
  const type = field(d.responseHeaders, "content-type").split(";")[0].trim().toLowerCase();
  if (type === "application/x-xpinstall") return false;
  const how = field(d.responseHeaders, "content-disposition").trim().toLowerCase();
  if (how && !how.startsWith("inline") && !how.startsWith("filename")) return true;
  if (type.startsWith("application/")) return !OWN.test(type);
  return /^(video|audio)\//.test(type) && player.canPlayType(type) === "";
}

/** The cookies for these addresses, in the format of cookies.txt. */
async function cookies(urls, storeId) {
  const lines = new Set();
  for (const url of new Set(urls)) {
    for (const c of await browser.cookies.getAll({ url, storeId, firstPartyDomain: null })) {
      lines.add([c.domain, c.hostOnly ? "FALSE" : "TRUE", c.path, c.secure ? "TRUE" : "FALSE", 0, c.name, c.value].join("\t"));
    }
  }
  return [...lines].join("\n");
}

browser.webRequest.onHeadersReceived.addListener(async (d) => {
  if (!catching || !isFile(d)) return {};
  await ready;
  const steps = ways.get(d.requestId) || [{ url: d.url, get: d.method === "GET", referer: "", agent: navigator.userAgent }];
  // What was sent along with a form can't be sent again, only what came after.
  const mine = steps.slice(steps.findLastIndex((s) => !s.get) + 1);
  if (!catching || !mine.length) return {};
  const type = field(d.responseHeaders, "content-type").toLowerCase();
  const torrent = type.includes("x-bittorrent") || /\.torrent"?$/i.test(field(d.responseHeaders, "content-disposition")) || /\.torrent$/i.test(new URL(d.url).pathname);
  const message = { do: torrent ? "torrent" : "file", link: mine[0].url, referer: mine[0].referer, agent: mine[0].agent, cookies: "" };
  try {
    message.cookies = await cookies(mine.map((s) => s.url), d.cookieStoreId);
  } catch (e) {
    console.warn("Demuse: no cookies", e);
  }
  // Firefox goes on by itself if Demuse isn't there.
  if (!await tell(message)) {
    complain("Firefox downloads this by itself. Is Demuse installed?");
    return {};
  }
  if (d.type === "main_frame") closeEmpty(d.tabId);
  return { cancel: true };
}, { urls: ["<all_urls>"], types: ["main_frame", "sub_frame"] }, ["blocking", "responseHeaders"]);

/** A tab that was only opened for the download has nothing to show. */
function closeEmpty(id) {
  setTimeout(async () => {
    try {
      const t = await browser.tabs.get(id);
      // Firefox only tells the addresses of real pages.
      if ((t.url || "about:blank") === "about:blank" && t.openerTabId !== undefined) await browser.tabs.remove(id);
    } catch { /* gone already */ }
  }, 300);
}

// ── YouTube ──────────────────────────────────────────────────────────────────

browser.runtime.onMessage.addListener(async (m) => {
  if (!/^[\w-]{11}$/.test(m?.video)) return;
  if (!await tell({ do: "video", link: `https://www.youtube.com/watch?v=${m.video}` })) complain("Is it installed on this computer?");
});
