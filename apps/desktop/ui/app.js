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
  sendPaths: new Map(),   // transfer id -> { device, paths } for "Try again"
  pendingSends: [],       // sends started but not yet given an id
  incoming: [],           // queue of incoming offers awaiting a decision
  pair: null,             // current pairing dialog state
  menuDevice: null,
  sawDevicesAt: 0,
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

const OS_NAME = { macos: "Mac", windows: "Windows", linux: "Linux" };
const osName = (os) => OS_NAME[os] || os || "";

function describe(t) {
  if (t.files === 0 && t.has_text) return "a message";
  if (t.files === 1 && t.names.length === 1) return `“${t.names[0]}”`;
  const shown = t.names.slice(0, 2).join(", ");
  return `${t.files} files${shown ? ` (${shown}${t.names.length > 2 ? ", …" : ""})` : ""}`;
}

function toast(msg, kind = "") {
  const el = h("div", { class: `toast ${kind}`, text: msg });
  $("toasts").append(el);
  setTimeout(() => el.remove(), kind === "error" ? 7000 : 4000);
}

function errText(e) {
  return typeof e === "string" ? e : (e && e.message) || String(e);
}

// ───────────────────────── devices ─────────────────────────

function renderDevices() {
  const mine = state.devices.filter((d) => d.paired)
    .sort((a, b) => (b.online - a.online) || a.name.localeCompare(b.name));
  const nearby = state.devices.filter((d) => !d.paired && d.online);

  const grid = $("my-devices");
  grid.replaceChildren(...mine.map((d) => h("button", {
    class: `tile ${d.online ? "online" : "offline"}`,
    "data-id": d.id,
    title: d.online ? `Send to ${d.name}` : `${d.name} is offline`,
    onclick: (e) => openDeviceMenu(d, e.currentTarget),
  },
  h("span", { class: "os", text: osName(d.os) }),
  h("span", { class: "art" }, svg(ICON.laptop)),
  h("span", { class: "name", text: d.name }),
  h("span", { class: "status" }, h("i", { class: `dot ${d.online ? "on" : ""}` }), d.online ? "Online" : "Offline"))));

  $("no-devices").hidden = mine.length > 0;
  $("drop-hint").hidden = !mine.some((d) => d.online);

  $("nearby-section").hidden = nearby.length === 0;
  $("nearby").replaceChildren(...nearby.map((d) => h("div", { class: "row-card" },
    h("span", { class: "art" }, svg(ICON.laptop)),
    h("div", { class: "grow" },
      h("div", { class: "title", text: d.name }),
      h("div", { class: "sub", text: `${osName(d.os)} · not paired` })),
    h("button", { class: "btn primary small", onclick: () => startPairing(d) }, "Pair"))));

  if (state.devices.some((d) => d.online)) state.sawDevicesAt = Date.now();
  updateHelp();
}

function updateHelp() {
  // Show tips if nothing has been visible for a while.
  const quiet = !state.devices.some((d) => d.online) && Date.now() - state.startedAt > 8000;
  $("help").hidden = !quiet;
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
      trackSend(d.id, null);
      await invoke("send_clipboard", { id: d.id }).catch((e) => sendFailed(d.id, e));
    } else if (action === "forget") {
      if (confirm(`Forget “${d.name}”? It won't be able to send you files until you pair again.`)) {
        await invoke("forget", { id: d.id });
        toast(`Forgot ${d.name}`);
      }
    }
  } catch (e) {
    toast(errText(e), "error");
  }
}

// ───────────────────────── sending ─────────────────────────

function trackSend(device, paths) {
  state.pendingSends.push({ device, paths, at: Date.now() });
}

function sendFailed(device, e) {
  // Errors after the transfer started are shown on its row; only report
  // errors that happened before it got that far.
  const i = state.pendingSends.findIndex((p) => p.device === device);
  if (i >= 0) {
    state.pendingSends.splice(i, 1);
    toast(errText(e), "error");
  }
}

function startSend(device, paths, resume = null) {
  const dev = state.devices.find((d) => d.id === device);
  if (!dev || !dev.paired) return toast("Pair with this device first.", "error");
  if (!dev.online) return toast(`${dev.name} is offline.`, "error");
  trackSend(device, paths);
  invoke("send_paths", { id: device, paths, resume }).catch((e) => sendFailed(device, e));
}

// ───────────────────────── transfers ─────────────────────────

function onStarted(t) {
  const existing = state.transfers.get(t.id);
  if (t.direction === "send") {
    const i = state.pendingSends.findIndex((p) => p.device === t.peer);
    if (i >= 0) {
      const p = state.pendingSends.splice(i, 1)[0];
      if (p.paths) state.sendPaths.set(t.id, { device: t.peer, paths: p.paths });
    }
  }
  state.transfers.set(t.id, {
    ...t, done: existing?.done || 0, status: "active", message: "",
    startedAt: performance.now(), samples: [], savedTo: [],
  });
  renderTransfers();
}

function onProgress(id, done, total) {
  const t = state.transfers.get(id);
  if (!t) return;
  const now = performance.now();
  t.samples.push([now, done]);
  while (t.samples.length > 2 && now - t.samples[0][0] > 3000) t.samples.shift();
  t.done = done;
  t.total_bytes = total;
  renderTransfers();
}

function finish(id, status, message = "", savedTo = []) {
  const t = state.transfers.get(id);
  if (!t) return;
  t.status = status;
  t.message = message;
  t.savedTo = savedTo;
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
    const list = [...state.transfers.values()].reverse();
    $("transfers-section").hidden = list.length === 0;
    $("transfers").replaceChildren(...list.map(transferRow));
  });
}

function transferRow(t) {
  const sending = t.direction === "send";
  const pct = t.total_bytes ? Math.min(100, (t.done / t.total_bytes) * 100) : (t.status === "done" ? 100 : 0);
  const what = describe(t);
  const title = sending ? `${what} → ${t.peer_name}` : `${what} from ${t.peer_name}`;
  let sub = "";
  let actions = [];

  if (t.status === "active") {
    const sp = speedOf(t);
    const left = sp > 0 ? (t.total_bytes - t.done) / sp : NaN;
    sub = t.done === 0 && sending ? "Waiting for the other device…"
      : `${size(t.done)} of ${size(t.total_bytes)}${sp > 0 ? ` · ${size(sp)}/s · ${duration(left)} left` : ""}`;
    actions.push(h("button", { class: "btn small", onclick: () => invoke("cancel", { id: t.id }) }, "Cancel"));
  } else if (t.status === "done") {
    sub = t.files === 0 ? (sending ? "Sent" : "Copied to your clipboard")
      : `${sending ? "Sent" : "Received"} · ${size(t.total_bytes)}`;
    if (!sending && t.savedTo.length) {
      actions.push(h("button", { class: "btn small", onclick: () => invoke("reveal", { path: t.savedTo[0] }).catch((e) => toast(errText(e), "error")) }, "Show in folder"));
    }
  } else {
    sub = t.message;
    const retry = state.sendPaths.get(t.id);
    if (sending && retry && t.status === "failed") {
      actions.push(h("button", { class: "btn small", onclick: () => {
        state.transfers.delete(t.id);
        startSend(retry.device, retry.paths, t.id);
      } }, "Try again"));
    }
  }

  return h("div", { class: `row-card transfer ${t.status === "done" ? "done" : ""} ${["failed", "declined", "cancelled"].includes(t.status) ? "bad" : ""}` },
    h("span", { class: `art ${sending ? "send" : "receive"}` }, svg(sending ? ICON.up : ICON.down)),
    h("div", { class: "grow" },
      h("div", { class: "title", text: title }),
      h("div", { class: "sub", text: sub }),
      t.status === "active" || t.status === "done" ? h("div", { class: "bar" }, h("i", { style: `width:${pct}%` })) : null),
    ...actions);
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
  $("pair-no").textContent = p.phase === "error" ? "Close" : "Cancel";
  $("pair-text").textContent = {
    connecting: `Contacting ${p.name}…`,
    confirm: `Check that ${p.name} shows the same code, then confirm on both devices.`,
    waiting: `Waiting for ${p.name} to confirm…`,
    error: p.error || "Pairing didn't complete.",
  }[p.phase];
  if (!dlg.open) dlg.showModal();
}

async function startPairing(device) {
  state.pair = { peer: device.id, name: device.name, phase: "connecting" };
  showPair();
  try {
    await invoke("pair", { id: device.id });
    state.pair = null;
    showPair();
    toast(`Paired with ${device.name}. Drag files onto it to send.`);
  } catch (e) {
    if (state.pair && state.pair.peer === device.id) {
      state.pair = { ...state.pair, phase: "error", error: errText(e) };
      showPair();
    }
  }
}

function onPairCode(ev) {
  const name = ev.peer_name;
  if (state.pair && state.pair.peer === ev.peer) {
    Object.assign(state.pair, { pairId: ev.pair_id, code: ev.code, phase: "confirm" });
  } else {
    state.pair = { peer: ev.peer, name, pairId: ev.pair_id, code: ev.code, phase: "confirm", incoming: true };
  }
  showPair();
}

function onPairFinished(ev) {
  if (!state.pair || state.pair.peer !== ev.peer) return;
  if (state.pair.incoming) {
    const name = state.pair.name;
    state.pair = null;
    showPair();
    if (ev.success) toast(`Paired with ${name}.`);
    else toast(ev.error || "Pairing didn't complete.", "error");
  } else if (!ev.success) {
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
  $("me-dot").classList.toggle("on", state.info.settings.visible);
  $("me").title = state.info.settings.visible ? "This device — visible to your devices" : "This device — hidden on this network";
  updateHelp();
}

// ───────────────────────── choose device (Send with Sharere) ─────────────────────────

function chooseDevice(paths) {
  const online = state.devices.filter((d) => d.paired && d.online);
  if (online.length === 1) return startSend(online[0].id, paths);
  $("choose-text").textContent = online.length
    ? `${paths.length} item${paths.length === 1 ? "" : "s"} selected.`
    : "None of your devices are online right now.";
  $("choose-list").replaceChildren(...online.map((d) => h("button", {
    class: "row-card", style: "cursor:pointer;text-align:left",
    onclick: () => { $("choose-dialog").close(); startSend(d.id, paths); },
  }, h("span", { class: "art" }, svg(ICON.laptop)), h("div", { class: "grow" }, h("div", { class: "title", text: d.name })))));
  $("choose-dialog").showModal();
}

// ───────────────────────── drag and drop ─────────────────────────

function tileAt(pos) {
  if (!pos) return null;
  const r = window.devicePixelRatio || 1;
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
    case "declined": dropIncoming(ev.id); finish(ev.id, "declined", "The other device declined."); break;
    case "cancelled": dropIncoming(ev.id); finish(ev.id, "cancelled", "Cancelled."); break;
    case "failed": dropIncoming(ev.id); finish(ev.id, "failed", ev.error); break;
    case "incoming": state.incoming.push(ev.transfer); showIncoming(); break;
    case "text_received": toast(`Text from ${ev.from_name} copied to your clipboard`); break;
    case "pair_code": onPairCode(ev); break;
    case "pair_finished": onPairFinished(ev); break;
  }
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
  document.addEventListener("keydown", (e) => { if (e.key === "Escape") closeMenu(); });

  $("pair-yes").addEventListener("click", () => {
    const p = state.pair;
    if (!p || !p.pairId) return;
    invoke("confirm_pair", { pair: p.pairId, accept: true });
    p.phase = "waiting";
    showPair();
  });
  $("pair-no").addEventListener("click", () => {
    const p = state.pair;
    if (p && p.pairId && p.phase !== "error") invoke("confirm_pair", { pair: p.pairId, accept: false });
    state.pair = null;
    showPair();
  });
  $("pair-dialog").addEventListener("cancel", (e) => { e.preventDefault(); $("pair-no").click(); });

  $("incoming-yes").addEventListener("click", () => answerIncoming(true));
  $("incoming-no").addEventListener("click", () => answerIncoming(false));
  $("incoming-dialog").addEventListener("cancel", (e) => { e.preventDefault(); answerIncoming(false); });

  $("choose-cancel").addEventListener("click", () => $("choose-dialog").close());

  $("settings-form").addEventListener("submit", saveSettings);
  $("set-cancel").addEventListener("click", () => $("settings-dialog").close());
  $("set-dir-btn").addEventListener("click", async () => {
    const dir = await invoke("choose_folder").catch(() => null);
    if (dir) $("set-dir").value = dir;
  });
}

async function init() {
  state.startedAt = Date.now();
  wireUi();
  await listen("sharere://event", (e) => onEvent(e.payload));
  await listen("sharere://devices", (e) => { state.devices = e.payload; renderDevices(); });
  await listen("sharere://send-to", (e) => startSend(e.payload.device, e.payload.paths));
  await listen("sharere://send-request", (e) => chooseDevice(e.payload));
  await listen("sharere://fatal", (e) => toast(`Sharere couldn't start: ${e.payload}`, "error"));
  await listen("sharere://ready", async () => {
    await refreshInfo().catch(() => {});
    state.devices = await invoke("list_devices").catch(() => state.devices);
    renderDevices();
  });
  await setupDragDrop();

  // The node may have started before we subscribed: poll until it answers.
  for (let i = 0; i < 100 && !state.info; i++) {
    try {
      await refreshInfo();
      state.devices = await invoke("list_devices");
      renderDevices();
    } catch {
      await new Promise((r) => setTimeout(r, 300));
    }
  }
  setInterval(updateHelp, 2000);
}

init();
