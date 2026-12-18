// Sharere window logic. No framework, no build step.
// Everything that comes from another device (names, file names, text) is
// inserted with textContent only — never as HTML.
"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { getCurrentWebview } = window.__TAURI__.webview;

const $ = (id) => document.getElementById(id);

const state = {
  info: null,
  devices: [],
  transfers: new Map(),   // id -> transfer view model
  rows: new Map(),        // id -> { el, title, sub, bar, actions, key }
  sendPaths: new Map(),   // transfer id -> { device, paths } for "Try again"
  sendGen: new Map(),     // transfer id -> number of the latest attempt
  incoming: [],           // queue of incoming offers awaiting a decision
  pair: null,             // current pairing dialog state
  cancelledPairs: new Set(), // peers whose pairing the user cancelled while connecting
  menuDevice: null,
  choosing: null,         // { paths } or { text: true } waiting for "send to which device?"
  startedAt: Date.now(),
};

// ───────────────────────── helpers ─────────────────────────

function h(tag, attrs = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") el.className = v;
    else if (k === "text") el.textContent = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

function svg(paths, viewBox = "0 0 24 24") {
  const s = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  s.setAttribute("viewBox", viewBox);
  s.setAttribute("aria-hidden", "true");
  for (const d of paths) {
    const p = document.createElementNS("http://www.w3.org/2000/svg", "path");
    p.setAttribute("d", d);
    s.append(p);
  }
  return s;
}
const ICON = {
  laptop: ["M4 6.5A1.5 1.5 0 0 1 5.5 5h13A1.5 1.5 0 0 1 20 6.5V15H4z", "M2 18h20l-1.2 1.4a1.5 1.5 0 0 1-1.1.6H4.3a1.5 1.5 0 0 1-1.1-.6z"],
  up: ["M12 19V5", "M6 11l6-6 6 6"],
  down: ["M12 5v14", "M6 13l6 6 6-6"],
};

function size(b) {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let v = b, i = 0;
  while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
  return i === 0 ? `${b} B` : `${v.toFixed(v < 10 ? 1 : 0)} ${u[i]}`;
}

function duration(s) {
  if (!isFinite(s) || s < 0) return "";
  if (s < 60) return `${Math.max(1, Math.round(s))} s`;
  if (s < 3600) return `${Math.round(s / 60)} min`;
  return `${(s / 3600).toFixed(1)} h`;
}

function newId() {
  const b = new Uint8Array(16);
  crypto.getRandomValues(b);
  return [...b].map((x) => x.toString(16).padStart(2, "0")).join("");
}

const baseName = (p) => p.split(/[\\/]/).filter(Boolean).pop() || p;

const OS_NAME = { macos: "Mac", windows: "Windows", linux: "Linux" };
const osName = (os) => OS_NAME[os] || os || "";

function describe(t) {
  const files = t.files || 0, folders = t.folders || 0, names = t.names || [];
  if (files === 0 && folders === 0) return t.has_text ? "a message" : "nothing";
  if (names.length === 1) {
    if (files === 1 && folders === 0) return `“${names[0]}”`;
    return files ? `“${names[0]}” (${files} file${files === 1 ? "" : "s"})` : `the folder “${names[0]}”`;
  }
  const shown = names.slice(0, 2).join(", ");
  const what = files ? `${files} file${files === 1 ? "" : "s"}` : `${folders} folders`;
  return `${what}${shown ? ` (${shown}${names.length > 2 ? ", …" : ""})` : ""}`;
}

function toast(msg, kind = "") {
  const el = h("div", { class: `toast ${kind}`, text: msg });
  $("toasts").append(el);
  setTimeout(() => el.remove(), kind === "error" ? 8000 : 4500);
}

function errText(e) {
  return typeof e === "string" ? e : (e && e.message) || String(e);
}

/** In-app confirmation (window.confirm doesn't work inside the app window). */
function ask(title, text, okLabel = "OK") {
  return new Promise((resolve) => {
    const dlg = $("confirm-dialog");
    $("confirm-title").textContent = title;
    $("confirm-text").textContent = text;
    $("confirm-yes").textContent = okLabel;
    const done = (v) => { dlg.close(); $("confirm-yes").onclick = $("confirm-no").onclick = null; resolve(v); };
    $("confirm-yes").onclick = () => done(true);
    $("confirm-no").onclick = () => done(false);
    dlg.oncancel = (e) => { e.preventDefault(); done(false); };
    dlg.showModal();
  });
}

// ───────────────────────── devices ─────────────────────────

/** Online, but its Sharere can't receive from this one (another version). */
const needsUpdate = (d) => d.online && d.compatible === false;

function renderDevices() {
  const mine = state.devices.filter((d) => d.paired)
    .sort((a, b) => (b.online - a.online) || a.name.localeCompare(b.name));
  const nearby = state.devices.filter((d) => !d.paired && d.online);

  $("my-devices").replaceChildren(...mine.map((d) => h("button", {
    class: `tile ${d.online ? "online" : "offline"}`,
    "data-id": d.id,
    title: needsUpdate(d) ? `${d.name} has Sharere ${d.version}, which can't receive from this version`
      : d.online ? `Send to ${d.name}` : `${d.name} is offline`,
    onclick: (e) => openDeviceMenu(d, e.currentTarget),
  },
  h("span", { class: "os", text: osName(d.os) }),
  h("span", { class: "art" }, svg(ICON.laptop)),
  h("span", { class: "name", text: d.name }),
  needsUpdate(d)
    ? h("span", { class: "status" }, h("i", { class: "dot warn" }), "Needs update")
    : h("span", { class: "status" }, h("i", { class: `dot ${d.online ? "on" : ""}` }), d.online ? "Online" : "Offline"))));

  $("no-devices").hidden = mine.length > 0;
  $("drop-hint").hidden = !mine.some((d) => d.online);
  $("drop-hint").textContent = `Drag files onto a device, or press ${state.info?.os === "macos" ? "⌘V" : "Ctrl+V"} to send what you copied`;

  $("nearby-section").hidden = nearby.length === 0;
  $("nearby").replaceChildren(...nearby.map((d) => h("div", { class: "row-card" },
    h("span", { class: "art" }, svg(ICON.laptop)),
    h("div", { class: "grow" },
      h("div", { class: "title", text: d.name }),
      h("div", { class: "sub", text: `${osName(d.os)} · not paired${needsUpdate(d) ? ` · Sharere ${d.version}, needs update` : ""}` })),
    h("button", { class: "btn primary small", onclick: () => startPairing(d) }, "Pair"))));

  updateHelp();
  if (state.choosing) renderChooser();
}

function updateHelp() {
  const quiet = !state.devices.some((d) => d.online) && Date.now() - state.startedAt > 8000;
  $("help").hidden = !quiet || !state.info;
  $("help-mac").hidden = state.info?.os !== "macos";
  $("help-win").hidden = state.info?.os !== "windows";
}

function openDeviceMenu(device, anchor) {
  const menu = $("device-menu");
  state.menuDevice = device;
  for (const b of menu.querySelectorAll("button")) {
    b.disabled = b.dataset.action !== "forget" && !device.online;
  }
  menu.hidden = false;
  const r = anchor.getBoundingClientRect();
  const mw = menu.offsetWidth, mh = menu.offsetHeight;
  menu.style.left = `${Math.min(r.left, window.innerWidth - mw - 8)}px`;
  menu.style.top = `${r.bottom + 6 + mh > window.innerHeight ? r.top - mh - 6 : r.bottom + 6}px`;
  menu.querySelector("button:not(:disabled)")?.focus();
}

function closeMenu() {
  $("device-menu").hidden = true;
  state.menuDevice = null;
}

async function onMenuAction(action) {
  const d = state.menuDevice;
  closeMenu();
  if (!d) return;
  try {
    if (action === "files" || action === "folders") {
      const paths = await invoke("pick", { folders: action === "folders" });
      if (paths.length) startSend(d.id, paths);
    } else if (action === "clipboard") {
      sendClipboard(d.id, await invoke("clipboard_contents"));
    } else if (action === "forget") {
      const ok = await ask(`Forget “${d.name}”?`, "It won't be able to send you files until you pair again.", "Forget");
      if (ok) {
        await invoke("forget", { id: d.id });
        toast(`Forgot ${d.name}`);
      }
    }
  } catch (e) {
    toast(errText(e), "error");
  }
}

// ───────────────────────── sending ─────────────────────────

/** A row for a send we just started, before the app reports it. */
function addPendingRow(id, device, names, text = false) {
  state.transfers.set(id, {
    id, direction: "send", peer: device.id, peer_name: device.name,
    files: text ? 0 : names.length, folders: 0, names, has_text: text,
    total_bytes: 0, done: 0, status: "active", message: "", samples: [], savedTo: [],
  });
  renderTransfers();
}

function sendRejected(id, e) {
  const t = state.transfers.get(id);
  // If the app already reported the end of this transfer, keep that.
  if (t && t.status === "active") finish(id, "failed", errText(e));
  else if (!t) toast(errText(e), "error");
}

function canSendTo(deviceId) {
  const dev = state.devices.find((d) => d.id === deviceId);
  if (!dev || !dev.paired) { toast("Pair with this device first.", "error"); return null; }
  if (!dev.online) { toast(`${dev.name} is offline. Make sure it's on and on the same Wi-Fi.`, "error"); return null; }
  if (needsUpdate(dev)) {
    toast(`${dev.name} has Sharere ${dev.version}, which can't receive from this version (${state.info?.version ?? "?"}). Update Sharere on the older device.`, "error");
    return null;
  }
  return dev;
}

function startSend(deviceId, paths, resumeId = null) {
  const dev = canSendTo(deviceId);
  if (!dev) return false;
  // A second click on "Try again" must not start the same transfer twice.
  if (resumeId && state.transfers.get(resumeId)?.status === "active") return false;
  const id = resumeId || newId();
  // A late failure of an older attempt (e.g. from before a restart) must
  // not mark the attempt that is running now as failed.
  const gen = (state.sendGen.get(id) || 0) + 1;
  state.sendGen.set(id, gen);
  state.sendPaths.set(id, { device: deviceId, paths });
  addPendingRow(id, dev, paths.map(baseName));
  invoke("send_paths", { id: deviceId, paths, transfer: id }).catch((e) => {
    if (state.sendGen.get(id) === gen) sendRejected(id, e);
  });
  return true;
}

// ───────────────────────── transfers ─────────────────────────

function onStarted(t) {
  const existing = state.transfers.get(t.id);
  state.transfers.set(t.id, {
    ...t, done: existing?.done || 0, status: "active", message: "",
    samples: [], savedTo: [],
  });
  renderTransfers();
}

/** Sender: the connection dropped and Sharere is reconnecting to resume. */
function onReconnecting(id) {
  const t = state.transfers.get(id);
  if (!t || t.status !== "active") return;
  t.reconnecting = true;
  t.slow = null;
  t.samples = []; // no speed or time left while nothing moves
  renderTransfers();
}

/** Why the transfer is slow: `here` measured on this computer, `there`
 *  reported by the other one (sending side). Both null: not slow any more. */
function onSlow({ id, here, there }) {
  const t = state.transfers.get(id);
  if (!t) return;
  t.slow = here || there ? { here, there } : null;
  renderTransfers();
}

function slowText(t) {
  const s = t.slow;
  if (!s || t.status !== "active" || t.reconnecting) return "";
  const kind = (r) => r && Object.keys(r)[0];
  const lines = [];
  if (s.there) lines.push(explainSlow(s.there, t.peer_name));
  // The same congestion seen from both ends: say it once.
  if (s.here && kind(s.here) !== kind(s.there)) lines.push(explainSlow(s.here, null));
  return lines.join(" ");
}

/** The same sentences as `sharere_core::slow::explain`. */
function explainSlow(reason, device) {
  const [kind, v] = Object.entries(reason)[0] || [];
  const rate = (kb) => (kb >= 1000 ? `${(kb / 1000).toFixed(1)} MB/s` : `${kb} KB/s`);
  switch (kind) {
    case "other_traffic":
      return device
        ? `Other apps on ${device} are using the network (${rate(v.kb_per_s)}). Pausing big downloads, uploads or torrents there speeds this up.`
        : `Other apps on this computer are using the network (${rate(v.kb_per_s)}). Pausing big downloads, uploads or torrents speeds this up.`;
    case "weak_wifi":
      return device
        ? `${device}'s Wi-Fi link is slow (${v.link_mbps} Mbit/s). Moving it closer to the router, or using a network cable, speeds this up.`
        : `This computer's Wi-Fi link is slow (${v.link_mbps} Mbit/s). Moving closer to the router, or using a network cable, speeds this up.`;
    case "congested":
      return `The network is slow to respond (delays of ${v.delay_ms} ms): another device or app may be using it heavily.`;
    default:
      return "";
  }
}

function onProgress(id, done, total) {
  const t = state.transfers.get(id);
  if (!t) return;
  if (t.reconnecting && done > t.done) t.reconnecting = false;
  const now = performance.now();
  t.samples.push([now, done]);
  while (t.samples.length > 2 && now - t.samples[0][0] > 3000) t.samples.shift();
  t.done = done;
  t.total_bytes = total;
  renderTransfers();
}

function finish(id, status, message = "", savedTo = []) {
  const t = state.transfers.get(id);
  if (!t) {
    // A receive that failed before it started (e.g. not enough space).
    if (status === "failed" && message) toast(`A transfer couldn't be received: ${message}`, "error");
    return;
  }
  t.status = status;
  t.message = message;
  t.savedTo = savedTo;
  t.slow = null;
  if (status === "done") t.done = t.total_bytes;
  renderTransfers();
}

function speedOf(t) {
  if (t.samples.length < 2) return 0;
  const [t0, b0] = t.samples[0];
  const [t1, b1] = t.samples[t.samples.length - 1];
  return t1 > t0 ? ((b1 - b0) / (t1 - t0)) * 1000 : 0;
}

let renderQueued = false;
function renderTransfers() {
  if (renderQueued) return;
  renderQueued = true;
  requestAnimationFrame(() => {
    renderQueued = false;
    const ids = [...state.transfers.keys()].reverse();
    $("transfers-section").hidden = ids.length === 0;
    // Rows are kept and updated in place, so buttons stay clickable while
    // progress updates arrive.
    for (const [id, row] of state.rows) {
      if (!state.transfers.has(id)) { row.el.remove(); state.rows.delete(id); }
    }
    const list = $("transfers");
    ids.forEach((id, i) => {
      const row = updateRow(state.transfers.get(id));
      if (list.children[i] !== row.el) list.insertBefore(row.el, list.children[i] || null);
    });
  });
}

function updateRow(t) {
  let row = state.rows.get(t.id);
  if (!row) {
    const art = h("span", { class: "art" });
    const title = h("div", { class: "title" });
    const sub = h("div", { class: "sub" });
    const fill = h("i");
    const bar = h("div", { class: "bar" }, fill);
    const why = h("div", { class: "why", role: "status" });
    const actions = h("div", { class: "row-actions" });
    const el = h("div", { class: "row-card transfer" }, art, h("div", { class: "grow" }, title, sub, bar, why), actions);
    row = { el, art, title, sub, bar, fill, why, actions, key: "" };
    state.rows.set(t.id, row);
  }
  const sending = t.direction === "send";
  const bad = ["failed", "declined", "cancelled"].includes(t.status);
  row.el.className = `row-card transfer ${t.status === "done" ? "done" : ""} ${bad ? "bad" : ""}`;
  row.art.className = `art ${sending ? "send" : "receive"}`;
  if (!row.art.firstChild || row.art.dataset.dir !== t.direction) {
    row.art.replaceChildren(svg(sending ? ICON.up : ICON.down));
    row.art.dataset.dir = t.direction;
  }
  const what = describe(t);
  row.title.textContent = sending ? `${what} → ${t.peer_name}` : `${what} from ${t.peer_name}`;

  const textOnly = (t.files || 0) === 0 && (t.folders || 0) === 0 && t.has_text;
  let sub = "";
  if (t.status === "active") {
    const sp = speedOf(t);
    const left = sp > 0 ? (t.total_bytes - t.done) / sp : NaN;
    sub = t.reconnecting ? `${size(t.done)} of ${size(t.total_bytes)} · Connection lost, reconnecting…`
      : t.done === 0 && sending ? "Waiting for the other device…"
      : textOnly ? "Sending…"
      : `${size(t.done)} of ${size(t.total_bytes)}${sp > 0 ? ` · ${size(sp)}/s · ${duration(left)} left` : ""}`;
  } else if (t.status === "done") {
    sub = textOnly ? (sending ? "Sent" : (t.copied === false ? "Received" : "Copied to your clipboard"))
      : `${sending ? "Sent" : "Received"} · ${size(t.total_bytes)}`;
  } else {
    sub = t.message;
  }
  row.sub.textContent = sub;
  const pct = t.total_bytes ? Math.min(100, (t.done / t.total_bytes) * 100) : (t.status === "done" ? 100 : 0);
  row.bar.hidden = !["active", "done", "interrupted"].includes(t.status) || textOnly;
  row.fill.style.width = `${pct}%`;
  const why = slowText(t);
  if (row.why.textContent !== why) row.why.textContent = why;
  row.why.hidden = !why;

  // Rebuild buttons only when the set of actions changes.
  const retry = state.sendPaths.get(t.id);
  const key = `${t.status}|${!sending && t.savedTo.length > 0}|${sending && !!retry}`;
  if (key !== row.key) {
    row.key = key;
    const acts = [];
    if (t.status === "active") {
      const shownAt = performance.now();
      acts.push(h("button", { class: "btn small", onclick: () => {
        // This button appears where "Try again" was: ignore the second
        // click of a double-click, which would cancel the retry at once.
        if (performance.now() - shownAt < 600) return;
        invoke("cancel", { id: t.id }).catch(() => {});
      } }, "Cancel"));
    } else if (t.status === "done" && !sending && t.savedTo.length) {
      acts.push(h("button", { class: "btn small", onclick: () => invoke("reveal", { path: t.savedTo[0] }).catch((e) => toast(errText(e), "error")) }, "Show in folder"));
    } else if (t.status === "failed" && sending && retry) {
      // Resumes: the same id lets the receiver keep what it already has.
      acts.push(h("button", { class: "btn small", onclick: () => startSend(retry.device, retry.paths, t.id) }, "Try again"));
    }
    row.actions.replaceChildren(...acts);
  }
  return row;
}

/** The app restarted its network side: anything running has stopped. */
function onRestarted() {
  for (const t of state.transfers.values()) {
    if (t.status === "active") { t.status = "failed"; t.message = "Interrupted when Sharere restarted — try again."; }
  }
  state.incoming = [];
  showIncoming();
  renderTransfers();
}

// ───────────────────────── pairing ─────────────────────────

function showPair() {
  const p = state.pair;
  const dlg = $("pair-dialog");
  if (!p) { if (dlg.open) dlg.close(); return; }
  $("pair-title").textContent = `Pair with ${p.name}`;
  $("pair-code").hidden = !p.code;
  $("pair-code").textContent = p.code ? `${p.code.slice(0, 3)} ${p.code.slice(3)}` : "";
  $("pair-yes").hidden = p.phase !== "confirm";
  $("pair-no").textContent = p.phase === "error" || p.phase === "waiting" ? "Close" : "Cancel";
  $("pair-text").textContent = {
    connecting: `Contacting ${p.name}…`,
    confirm: `Check that ${p.name} shows the same code, then confirm on both devices.`,
    waiting: `Waiting for ${p.name} to confirm…`,
    error: p.error || "Pairing didn't complete.",
  }[p.phase];
  if (!dlg.open) dlg.showModal();
}

async function startPairing(device) {
  state.cancelledPairs.delete(device.id);
  state.pair = { peer: device.id, name: device.name, phase: "connecting" };
  showPair();
  try {
    await invoke("pair", { id: device.id });
    if (state.pair && state.pair.peer === device.id) { state.pair = null; showPair(); }
    toast(`Paired with ${device.name}. Drag files onto it to send.`);
  } catch (e) {
    if (state.pair && state.pair.peer === device.id) {
      state.pair = { ...state.pair, phase: "error", error: errText(e) };
      showPair();
    }
  } finally {
    // A cancel that never met a code must not decline the next request.
    state.cancelledPairs.delete(device.id);
  }
}

function onPairCode(ev) {
  // The user cancelled this pairing while it was still connecting.
  if (state.cancelledPairs.has(ev.peer)) {
    state.cancelledPairs.delete(ev.peer);
    invoke("confirm_pair", { pair: ev.pair_id, accept: false });
    return;
  }
  if (state.pair && state.pair.peer === ev.peer) {
    Object.assign(state.pair, { pairId: ev.pair_id, code: ev.code, phase: "confirm" });
  } else if (state.pair && state.pair.phase !== "error") {
    // Already busy with another pairing: refuse the newcomer.
    invoke("confirm_pair", { pair: ev.pair_id, accept: false });
    return;
  } else {
    state.pair = { peer: ev.peer, name: ev.peer_name, pairId: ev.pair_id, code: ev.code, phase: "confirm", incoming: true };
  }
  showPair();
}

function onPairFinished(ev) {
  if (!state.pair || state.pair.pairId !== ev.pair_id) return;
  if (ev.success) {
    const name = state.pair.name;
    state.pair = null;
    showPair();
    toast(`Paired with ${name}.`);
  } else {
    state.pair = { ...state.pair, phase: "error", error: ev.error || "Pairing didn't complete." };
    showPair();
  }
}

// ───────────────────────── incoming (ask mode) ─────────────────────────

function showIncoming() {
  const dlg = $("incoming-dialog");
  const t = state.incoming[0];
  if (!t) { if (dlg.open) dlg.close(); return; }
  $("incoming-text").textContent = `${t.peer_name} wants to send you ${describe(t)}${t.total_bytes ? ` (${size(t.total_bytes)})` : ""}.`;
  if (!dlg.open) dlg.showModal();
}

function queueIncoming(t) {
  const i = state.incoming.findIndex((x) => x.id === t.id);
  if (i >= 0) state.incoming[i] = t; else state.incoming.push(t);
  showIncoming();
}

function answerIncoming(accept) {
  const t = state.incoming.shift();
  if (t) invoke("respond", { id: t.id, accept }).catch(() => {});
  showIncoming();
}

function dropIncoming(id) {
  const before = state.incoming.length;
  state.incoming = state.incoming.filter((t) => t.id !== id);
  if (state.incoming.length !== before) showIncoming();
}

// ───────────────────────── settings ─────────────────────────

async function openSettings() {
  try {
    state.info = await invoke("app_info");
  } catch (e) {
    return toast(errText(e), "error");
  }
  const s = state.info.settings;
  $("set-name").value = s.device_name;
  $("set-dir").value = s.download_dir;
  $("set-ask").checked = s.ask_before_receiving;
  $("set-visible").checked = s.visible;
  $("set-autostart").checked = state.info.autostart;
  $("set-id").textContent = state.info.id;
  $("settings-dialog").showModal();
}

async function saveSettings(e) {
  e.preventDefault();
  const settings = {
    device_name: $("set-name").value.trim(),
    download_dir: $("set-dir").value,
    ask_before_receiving: $("set-ask").checked,
    visible: $("set-visible").checked,
  };
  const restarts = settings.visible !== state.info.settings.visible;
  const busy = [...state.transfers.values()].some((t) => t.status === "active");
  if (restarts && busy && !(await ask("Stop running transfers?", "Changing visibility restarts Sharere's network connection, which stops transfers in progress.", "Continue"))) {
    return;
  }
  try {
    await invoke("save_settings", { settings });
    if ($("set-autostart").checked !== state.info.autostart) {
      await invoke("set_autostart", { enabled: $("set-autostart").checked });
    }
    $("settings-dialog").close();
    await refreshInfo();
    toast("Settings saved");
  } catch (err) {
    toast(errText(err), "error");
  }
}

async function refreshInfo() {
  state.info = await invoke("app_info");
  $("me-name").textContent = state.info.settings.device_name;
  $("set-version").textContent = state.info.version;
  $("me-dot").classList.toggle("on", state.info.settings.visible);
  $("me").title = state.info.settings.visible ? "This device — visible to your devices" : "This device — hidden on this network";
  $("fatal").hidden = true;
  updateHelp();
}

// ───────────────────────── choose device (Send with Sharere) ─────────────────────────

async function takePendingPaths() {
  const paths = await invoke("take_pending_paths").catch(() => []);
  if (paths.length) chooseDevice({ paths });
}

/** Sends what's on the clipboard (from `clipboard_contents`): copied files
 *  or a saved image like any files, text as a message. */
function sendClipboard(deviceId, c) {
  if (c.kind === "text") {
    const d = state.devices.find((x) => x.id === deviceId);
    if (!d) return;
    const id = newId();
    addPendingRow(id, d, ["Clipboard text"], true);
    invoke("send_clipboard", { id: d.id, transfer: id }).catch((e) => sendRejected(id, e));
  } else {
    startSend(deviceId, c.paths);
  }
}

/** Cmd/Ctrl+V in the window: send what's on the clipboard, to the only
 *  device that's online, or ask which one. */
async function pasteToSend() {
  let c;
  try {
    c = await invoke("clipboard_contents");
  } catch (e) {
    return toast(errText(e), "error");
  }
  const what = c.kind === "text" ? { text: true } : { paths: c.paths };
  const online = state.devices.filter((d) => d.paired && d.online && d.compatible !== false);
  if (online.length === 1) sendClipboard(online[0].id, c);
  else chooseDevice(what);
}

function chooseDevice(what) {
  state.choosing = what;
  renderChooser();
  if (!$("choose-dialog").open) $("choose-dialog").showModal();
}

/** Re-drawn whenever devices change, so a device coming online appears. */
function renderChooser() {
  const what = state.choosing;
  const paths = what.paths || [];
  const online = state.devices.filter((d) => d.paired && d.online);
  $("choose-text").textContent = !online.length
    ? "Looking for your devices… Make sure the other laptop has Sharere open on the same Wi-Fi."
    : what.text ? "The text you copied."
    : `${paths.length} item${paths.length === 1 ? "" : "s"} selected.`;
  $("choose-list").replaceChildren(...online.map((d) => h("button", {
    class: "row-card", style: "cursor:pointer;text-align:left",
    onclick: () => { closeChooser(); sendClipboard(d.id, what.text ? { kind: "text" } : { kind: "files", paths }); },
  }, h("span", { class: "art" }, svg(ICON.laptop)), h("div", { class: "grow" }, h("div", { class: "title", text: d.name })))));
}

function closeChooser() {
  state.choosing = null;
  if ($("choose-dialog").open) $("choose-dialog").close();
}

// ───────────────────────── drag and drop ─────────────────────────

function tileAt(pos) {
  if (!pos) return null;
  // Windows reports physical pixels; macOS and Linux report the same
  // logical coordinates the page uses.
  const r = state.info?.os === "windows" ? (window.devicePixelRatio || 1) : 1;
  const el = document.elementFromPoint(pos.x / r, pos.y / r);
  return el ? el.closest(".tile") : null;
}

function setDropTarget(tile) {
  for (const t of document.querySelectorAll(".tile.drop-target")) if (t !== tile) t.classList.remove("drop-target");
  if (tile && tile.classList.contains("online")) tile.classList.add("drop-target");
}

async function setupDragDrop() {
  await getCurrentWebview().onDragDropEvent((event) => {
    const p = event.payload;
    if (p.type === "enter" || p.type === "over") {
      document.body.classList.add("dragging");
      setDropTarget(tileAt(p.position));
    } else if (p.type === "drop") {
      document.body.classList.remove("dragging");
      const tile = tileAt(p.position);
      setDropTarget(null);
      if (!p.paths || !p.paths.length) return;
      const device = tile && state.devices.find((d) => d.id === tile.dataset.id);
      if (device) startSend(device.id, p.paths);
      else if (state.devices.some((d) => d.paired && d.online)) toast("Drop the files onto one of your devices.");
      else toast("None of your devices are online right now.", "error");
    } else {
      document.body.classList.remove("dragging");
      setDropTarget(null);
    }
  });
}

// ───────────────────────── events from the app ─────────────────────────

function onEvent(ev) {
  switch (ev.type) {
    case "started": onStarted(ev.transfer); break;
    case "progress": onProgress(ev.id, ev.done, ev.total); break;
    case "completed": finish(ev.id, "done", "", ev.saved_to); break;
    case "declined": {
      dropIncoming(ev.id);
      const t = state.transfers.get(ev.id);
      // On the sender, the reason says why (declined, not enough space…).
      if (t) finish(ev.id, "declined", t.direction === "send" ? `Not sent: ${ev.reason}` : "Declined.");
      break;
    }
    case "cancelled": dropIncoming(ev.id); finish(ev.id, "cancelled", "Cancelled."); break;
    case "reconnecting": onReconnecting(ev.id); break;
    case "slow": onSlow(ev); break;
    case "interrupted": {
      const t = state.transfers.get(ev.id);
      if (t) finish(ev.id, "interrupted", `Connection lost. It continues if ${t.peer_name} sends it again.`);
      break;
    }
    case "failed": dropIncoming(ev.id); finish(ev.id, "failed", ev.error); break;
    case "incoming": queueIncoming(ev.transfer); break;
    case "pair_code": onPairCode(ev); break;
    case "pair_finished": onPairFinished(ev); break;
  }
}

function onText({ id, from, text, copied }) {
  const t = state.transfers.get(id);
  if (t) { t.copied = copied; renderTransfers(); }
  if (copied) return state.replaying ? undefined : toast(`Text from ${from} copied to your clipboard`);
  // Couldn't copy it automatically: show it so it isn't lost, keeping any
  // earlier text that is still on screen.
  const dlg = $("text-dialog");
  const body = $("text-body");
  if (dlg.open && body.value) {
    $("text-title").textContent = "Texts received";
    body.value += `\n\n— from ${from} —\n${text}`;
  } else {
    $("text-title").textContent = `Text from ${from}`;
    body.value = text;
  }
  if (!dlg.open) dlg.showModal();
}

function onSkipped({ transfer, items }) {
  const n = items.length;
  const examples = items.slice(0, 3).map((i) => `${baseName(i.path)} (${i.reason})`).join("; ");
  toast(`${n} item${n === 1 ? " was" : "s were"} left out: ${examples}${n > 3 ? "; …" : ""}`, "error");
  const t = state.transfers.get(transfer);
  if (t) t.skipped = n;
}

// ───────────────────────── startup ─────────────────────────

function wireUi() {
  $("btn-settings").addEventListener("click", openSettings);
  $("btn-downloads").addEventListener("click", () => invoke("open_downloads").catch((e) => toast(errText(e), "error")));
  $("btn-clear").addEventListener("click", () => {
    for (const [id, t] of state.transfers) if (t.status !== "active") state.transfers.delete(id);
    renderTransfers();
  });
  $("device-menu").addEventListener("click", (e) => {
    const b = e.target.closest("button[data-action]");
    if (b && !b.disabled) onMenuAction(b.dataset.action);
  });
  document.addEventListener("click", (e) => {
    if (!$("device-menu").hidden && !e.target.closest("#device-menu, .tile")) closeMenu();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeMenu();
    // Paste to send, unless typing in a field or a dialog is open.
    const typing = e.target.closest?.("input, textarea, [contenteditable]");
    if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "v" && !typing
        && !document.querySelector("dialog[open]")) {
      e.preventDefault();
      pasteToSend();
    }
  });

  $("pair-yes").addEventListener("click", () => {
    const p = state.pair;
    if (!p || !p.pairId) return;
    invoke("confirm_pair", { pair: p.pairId, accept: true });
    p.phase = "waiting";
    showPair();
  });
  $("pair-no").addEventListener("click", () => {
    const p = state.pair;
    if (p) {
      if (p.pairId && p.phase === "confirm") invoke("confirm_pair", { pair: p.pairId, accept: false });
      // Still connecting: decline the code as soon as it arrives.
      if (p.phase === "connecting") state.cancelledPairs.add(p.peer);
    }
    state.pair = null;
    showPair();
  });
  $("pair-dialog").addEventListener("cancel", (e) => { e.preventDefault(); $("pair-no").click(); });

  $("incoming-yes").addEventListener("click", () => answerIncoming(true));
  $("incoming-no").addEventListener("click", () => answerIncoming(false));
  $("incoming-dialog").addEventListener("cancel", (e) => { e.preventDefault(); answerIncoming(false); });
  // Some engines close the dialog on Esc anyway; reopen it for the next offer.
  $("incoming-dialog").addEventListener("close", () => { if (state.incoming.length) setTimeout(showIncoming); });

  $("choose-cancel").addEventListener("click", closeChooser);
  $("choose-dialog").addEventListener("close", () => { state.choosing = null; });

  $("text-close").addEventListener("click", () => $("text-dialog").close());
  $("text-copy").addEventListener("click", () => {
    invoke("copy_text", { text: $("text-body").value })
      .then(() => { $("text-dialog").close(); toast("Copied"); })
      .catch(() => { $("text-body").select(); toast("Couldn't copy — select the text and copy it yourself.", "error"); });
  });

  $("settings-form").addEventListener("submit", saveSettings);
  $("set-cancel").addEventListener("click", () => $("settings-dialog").close());
  $("name-form").addEventListener("submit", saveName);
  $("set-update").addEventListener("click", () => checkUpdate(false));
  // Escape keeps the suggested name rather than leaving it unconfirmed.
  $("name-dialog").addEventListener("cancel", (e) => { e.preventDefault(); $("name-form").requestSubmit(); });
  $("set-diag").addEventListener("click", async () => {
    try {
      await invoke("copy_text", { text: await invoke("diagnostics") });
      toast("Diagnostics copied. They include device names and network addresses, so share them only with someone helping you.");
    } catch (e) { toast(`Couldn't copy diagnostics: ${errText(e)}`, "error"); }
  });
  $("set-logs").addEventListener("click", () => invoke("open_logs").catch((e) => toast(errText(e), "error")));
  $("set-quit").addEventListener("click", async () => {
    if (await ask("Quit Sharere?", "Your devices won't be able to send you files until you open it again.", "Quit")) invoke("quit");
  });
  $("set-dir-btn").addEventListener("click", async () => {
    const dir = await invoke("choose_folder").catch(() => null);
    if (dir) $("set-dir").value = dir;
  });
}

// ───────────────────────── updates ─────────────────────────

const UPDATE_EVERY = 6 * 60 * 60 * 1000;

/** Looks for a newer Sharere; `quiet` skips messages when there's none. */
async function checkUpdate(quiet = true) {
  let update = null;
  try {
    update = await invoke("check_update");
  } catch (e) {
    if (!quiet) toast(`Couldn't check for updates: ${errText(e)}`, "error");
    return;
  }
  if (!update) {
    if (!quiet) toast(`Sharere ${state.info?.version ?? ""} is the latest version.`);
    return;
  }
  $("update-bar").replaceChildren(
    h("p", {}, `Sharere ${update.version} is available. You have ${state.info?.version ?? "an older version"}.`),
    h("div", { class: "row-actions" },
      h("button", { class: "btn primary small", onclick: installUpdate }, "Update and restart"),
      h("button", { class: "btn small", onclick: () => { $("update-bar").hidden = true; } }, "Later")),
  );
  $("update-bar").hidden = false;
}

let installing = false;
async function installUpdate() {
  if (installing) return; // also while the question below is open
  installing = true;
  const busy = [...state.transfers.values()].some((t) => t.status === "active");
  if (busy && !(await ask("Stop running transfers?", "Updating restarts Sharere, which stops transfers in progress. They can be resumed afterwards.", "Update"))) {
    installing = false;
    return;
  }
  for (const b of $("update-bar").querySelectorAll("button")) b.disabled = true;
  $("update-bar").querySelector("p").textContent = "Downloading the update…";
  try {
    await invoke("install_update"); // restarts the app when done
  } catch (e) {
    installing = false;
    $("update-bar").hidden = true;
    toast(errText(e), "error");
  }
}

function showFatal(msg) {
  // Settings (and its Quit button) need a running app, so offer both here.
  $("fatal").replaceChildren(
    h("p", {}, `Sharere couldn't start: ${msg}`),
    h("div", { class: "row-actions" },
      h("button", { class: "btn small", onclick: retryStart }, "Try again"),
      h("button", { class: "btn small", onclick: () => invoke("quit") }, "Quit Sharere")),
  );
  $("fatal").hidden = false;
  $("me-name").textContent = "Not running";
}

let retrying = false;
async function retryStart() {
  if (retrying) return; // a double-click must not start twice
  retrying = true;
  for (const b of $("fatal").querySelectorAll("button")) b.disabled = true;
  try {
    await invoke("retry_start");
    $("fatal").hidden = true;
    await loadState();
  } catch (e) {
    showFatal(errText(e));
  } finally {
    retrying = false;
  }
}

/** Asks for this device's name once, on first launch. */
let askedForName = false;
function askForName() {
  if (askedForName || state.info?.settings?.name_confirmed !== false) return;
  askedForName = true;
  $("name-input").value = state.info.settings.device_name;
  $("name-dialog").showModal();
  $("name-input").select();
}

async function saveName(e) {
  e.preventDefault();
  const name = $("name-input").value.trim();
  if (!name) return;
  try {
    await invoke("save_settings", { settings: { ...state.info.settings, device_name: name } });
    $("name-dialog").close();
    await refreshInfo();
  } catch (err) {
    toast(errText(err), "error");
  }
}

/**
 * The window is destroyed when it's closed (to free its memory) and created
 * again when opened: rebuild the transfer list and open questions from what
 * the app recorded meanwhile. Once per window.
 */
let replayed = false;
async function replayJournal() {
  if (replayed) return;
  replayed = true;
  const entries = await invoke("journal").catch(() => []);
  state.replaying = true;
  try {
    for (const { channel, payload } of entries) {
      if (channel === "send") state.sendPaths.set(payload.id, { device: payload.device, paths: payload.paths });
      else if (channel === "text") onText(payload);
      else onEvent(payload);
    }
  } finally {
    state.replaying = false;
  }
}

/** Files picked in the tray's "Send files to ▸". */
async function takePendingSends() {
  for (const s of await invoke("take_pending_sends").catch(() => [])) startSend(s.device, s.paths);
}

let updatesScheduled = false;
async function loadState() {
  await refreshInfo();
  askForName();
  await replayJournal();
  if (!updatesScheduled) {
    updatesScheduled = true;
    setTimeout(() => checkUpdate(), 5000);
    setInterval(() => checkUpdate(), UPDATE_EVERY);
  }
  state.devices = await invoke("list_devices");
  renderDevices();
  for (const t of await invoke("pending_offers").catch(() => [])) queueIncoming(t);
  await takePendingPaths();
  await takePendingSends();
}

async function init() {
  wireUi();
  await listen("sharere://event", (e) => onEvent(e.payload));
  await listen("sharere://devices", (e) => { state.devices = e.payload; renderDevices(); });
  await listen("sharere://text", (e) => onText(e.payload));
  await listen("sharere://skipped", (e) => onSkipped(e.payload));
  await listen("sharere://send-to", () => takePendingSends());
  await listen("sharere://send-request", () => takePendingPaths());
  await listen("sharere://fatal", (e) => showFatal(e.payload));
  await listen("sharere://restarted", onRestarted);
  await listen("sharere://ready", () => loadState().catch(() => {}));
  await setupDragDrop();

  // The app may have started (or failed) before we were listening.
  for (;;) {
    try {
      if (await invoke("startup_status")) { await loadState(); break; }
    } catch (e) {
      showFatal(errText(e));
      break;
    }
    await new Promise((r) => setTimeout(r, 300));
  }
  setInterval(updateHelp, 2000);
}

init();
