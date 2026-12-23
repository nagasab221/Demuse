"use strict";
// Adds "Download video" to the menu that YouTube's player has of its own.

const SVG = "http://www.w3.org/2000/svg";
const MARK = "demuse-download";

/** The video in a player; the page's address may be about another one. */
function videoOf(player) {
  try {
    const id = player.wrappedJSObject.getVideoData().video_id;
    if (typeof id === "string" && id) return id;
  } catch { /* not every player says */ }
  const u = new URL(location.href);
  return u.searchParams.get("v") || u.pathname.match(/^\/(?:shorts|live)\/([\w-]{11})/)?.[1];
}

function item() {
  const part = (kind) => {
    const d = document.createElement("div");
    d.className = `ytp-menuitem${kind}`;
    return d;
  };
  const all = part(""), icon = part("-icon"), label = part("-label");
  const svg = document.createElementNS(SVG, "svg"), path = document.createElementNS(SVG, "path");
  for (const [k, v] of Object.entries({ viewBox: "0 0 24 24", width: 24, height: 24, fill: "none" })) svg.setAttribute(k, v);
  for (const [k, v] of Object.entries({ d: "M12 4v11m-5-4.5 5 5 5-5M5 20h14", stroke: "#fff", "stroke-width": 1.8, "stroke-linecap": "round", "stroke-linejoin": "round" })) path.setAttribute(k, v);
  svg.append(path);
  icon.append(svg);
  label.textContent = "Download video";
  all.classList.add(MARK);
  all.setAttribute("role", "menuitem");
  all.tabIndex = 0;
  all.append(icon, label, part("-content"));
  return all;
}

/** Puts it into the open menu. */
function add(menu, video) {
  const list = menu.querySelector(".ytp-panel-menu"), panel = menu.querySelector(".ytp-panel");
  if (!list || !panel) return;
  list.querySelector(`.${MARK}`)?.remove();
  const mine = item();
  const pick = (e) => {
    e.preventDefault();
    e.stopPropagation();
    browser.runtime.sendMessage({ video });
    // As if the click had been somewhere else: that closes it.
    for (const kind of ["mousedown", "mouseup", "click"]) document.body.dispatchEvent(new MouseEvent(kind, { bubbles: true }));
  };
  mine.addEventListener("click", pick);
  mine.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") pick(e); });
  list.prepend(mine);
  // YouTube sets the size to fit its own, the first time a little later.
  let frames = 20;
  const fit = () => {
    if (!mine.isConnected || !menu.getBoundingClientRect().height) return;
    resize(menu, panel, list);
    if (--frames) requestAnimationFrame(fit);
  };
  fit();
}

function resize(menu, panel, list) {
  // How much has to be scrolled is what's missing.
  const more = Math.max(...[panel, list].map((e) => e.scrollHeight - e.clientHeight));
  if (more > 0) {
    for (const e of [menu, panel, list]) e.style.height = `${parseFloat(e.style.height) + more}px`;
  }
  // It may not reach out of the window.
  const over = menu.getBoundingClientRect().bottom - innerHeight;
  if (over > 0) menu.style.top = `${Math.max(0, parseFloat(menu.style.top) - over)}px`;
}

document.addEventListener("contextmenu", (e) => {
  const player = e.target.closest?.(".html5-video-player");
  const video = player && videoOf(player);
  if (!video) return;
  // YouTube builds its menu the first time it's wanted.
  let tries = 0;
  const look = () => {
    const menu = [...document.querySelectorAll(".ytp-contextmenu")].find((m) => m.getBoundingClientRect().height > 0);
    if (menu) add(menu, video);
    else if (++tries < 30) requestAnimationFrame(look);
  };
  requestAnimationFrame(look);
}, true);
