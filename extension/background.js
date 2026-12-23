"use strict";
// Hands downloads to Demuse on this computer. Nothing goes anywhere else.

const HOST = "demuse";

/** The line to Demuse's helper. It stays open, so that Demuse can say something too. */
let line = null, count = 0;
/** Who waits for an answer, by the number of the question. */
const waiting = new Map();

function connect() {
  if (line) return line;
  const mine = line = browser.runtime.connectNative(HOST);
  mine.onMessage.addListener((m) => {
    if (typeof m.back === "string") takeBack(m.back, m.referer);
    else waiting.get(m.id)?.(m.ok === true);
  });
  mine.onDisconnect.addListener((p) => {
    if (p.error) console.warn("Demuse:", p.error);
    if (line !== mine) return;
    line = null;
    for (const done of [...waiting.values()]) done(false);
  });
  return mine;
}

/** Tells Demuse, and starts it if need be. True once it has taken it. */
function tell(message) {
  return new Promise((resolve) => {
    const id = ++count;
    const done = (ok) => {
      clearTimeout(late);
      waiting.delete(id);
      resolve(ok);
    };
    const late = setTimeout(done, 15000, false);
    waiting.set(id, done);
    try {
      connect().postMessage({ id, ...message });
    } catch (e) {
      console.warn("Demuse:", e);
      done(false);
    }
  });
}

// Downloads from before Firefox was closed can come back too.
connect();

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

/** The address without what Cloudflare adds after "are you a person". It sends
    the file as the answer to that, as if to a form. Empty if it's not that. */
function unchecked(url) {
  const u = new URL(url);
  const own = [...u.searchParams.keys()].filter((k) => k.startsWith("__cf_chl_"));
  if (!own.length) return "";
  own.forEach((k) => u.searchParams.delete(k));
  return u.href;
}

browser.webRequest.onSendHeaders.addListener((d) => {
  const steps = ways.get(d.requestId) || [];
  const checked = unchecked(d.url);
  steps.push({ url: checked || d.url, get: d.method === "GET" || !!checked, referer: field(d.requestHeaders, "referer"), agent: field(d.requestHeaders, "user-agent") });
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
  if (!isFile(d)) return {};
  if (given.has(d.tabId)) {
    given.delete(d.tabId);
    closeBlank(d.tabId);
    return {};
  }
  if (!catching) return {};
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
  await remember(message.link, d);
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

// ── What Demuse gives back ───────────────────────────────────────────────────

/** Where links were clicked: the window, and the container. */
const places = new Map();
/** Tabs in which Firefox downloads by itself, with the page the link was on. */
const given = new Map();

async function remember(link, d) {
  const place = { store: d.cookieStoreId, private: d.incognito };
  try {
    place.window = (await browser.tabs.get(d.tabId)).windowId;
  } catch { /* gone already */ }
  places.delete(link);
  places.set(link, place);
  if (places.size > 200) places.delete(places.keys().next().value);
}

/** Opens a link as if there was no Demuse. A tab can also show it if the site
    asks something first. */
async function takeBack(link, referer) {
  const place = places.get(link) || {};
  const how = { url: "about:blank" };
  if (place.store && !place.private) how.cookieStoreId = place.store;
  let tab;
  try {
    tab = await browser.tabs.create({ ...how, windowId: place.window });
  } catch {
    // That window is closed. What was private stays so.
    tab = place.private ? (await browser.windows.create({ incognito: true })).tabs[0] : await browser.tabs.create({ url: "about:blank" });
  }
  given.set(tab.id, referer || "");
  await browser.tabs.update(tab.id, { url: link });
}

browser.tabs.onRemoved.addListener((id) => given.delete(id));

browser.webRequest.onBeforeSendHeaders.addListener((d) => {
  const referer = given.get(d.tabId);
  if (!referer) return {};
  given.set(d.tabId, "");
  return { requestHeaders: [...d.requestHeaders.filter((h) => h.name.toLowerCase() !== "referer"), { name: "Referer", value: referer }] };
}, { urls: ["<all_urls>"], types: ["main_frame"] }, ["blocking", "requestHeaders"]);

/** Closes the tab for a link that was given back, once the download has begun. */
function closeBlank(id) {
  setTimeout(async () => {
    try {
      if (((await browser.tabs.get(id)).url || "about:blank") === "about:blank") await browser.tabs.remove(id);
    } catch { /* gone already */ }
  }, 1500);
}

// ── YouTube ──────────────────────────────────────────────────────────────────

browser.runtime.onMessage.addListener(async (m) => {
  if (!/^[\w-]{11}$/.test(m?.video)) return;
  if (!await tell({ do: "video", link: `https://www.youtube.com/watch?v=${m.video}` })) complain("Is it installed on this computer?");
});
