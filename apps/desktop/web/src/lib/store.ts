// Sharere window state and logic. React components read `state` (through
// `useStore`) and call the actions below; nothing here touches the DOM
// except drag-and-drop hit-testing.
//
// Everything that comes from another device (names, file names, text) is
// rendered by React as text, never as HTML.

import { useSyncExternalStore } from "react";
import { toast } from "sonner";
import { invoke, listen, onDragDrop, type DragDropPayload } from "./tauri";
import { baseName, describe, errText, newId } from "./format";

// ───────────────────────── types ─────────────────────────

export type Os = "macos" | "windows" | "linux" | string;

export interface Device {
  id: string;
  name: string;
  os: Os;
  paired: boolean;
  /** Paired, and its files are accepted without asking. */
  auto_accept?: boolean;
  online: boolean;
  addrs: string[];
  version?: string;
  compatible?: boolean;
  /** How it was last reached, while online. */
  path?: Path | null;
}

/** Same network, directly over the internet, or through a relay server. */
export type Path = "lan" | "direct" | "relay";

export interface Settings {
  device_name: string;
  download_dir: string;
  ask_before_receiving: boolean;
  visible: boolean;
  /** Send over the internet (on by default; older versions don't send it). */
  internet?: boolean;
  name_confirmed?: boolean;
}

export interface AppInfo {
  id: string;
  version: string;
  os: Os;
  autostart: boolean;
  /** Installed as a Linux package: removing it needs one more step. */
  package?: boolean;
  settings: Settings;
}

/** A transfer as the app reports it in "started" / "incoming". */
export interface TransferInfo {
  id: string;
  direction: "send" | "receive";
  peer: string;
  peer_name: string;
  files: number;
  folders: number;
  total_bytes: number;
  names: string[];
  has_text: boolean;
}

type SlowReason = Record<string, any> | null;

export type Status = "active" | "done" | "failed" | "declined" | "cancelled" | "interrupted";

export interface Transfer extends TransferInfo {
  done: number;
  status: Status;
  message: string;
  samples: [number, number][];
  savedTo: string[];
  reconnecting?: boolean;
  slow?: { here: SlowReason; there: SlowReason } | null;
  copied?: boolean;
  skipped?: number;
  path?: Path;
}

export interface Pairing {
  peer: string;
  name: string;
  phase: "connecting" | "confirm" | "waiting" | "error";
  pairId?: string;
  code?: string;
  error?: string;
  incoming?: boolean;
  /** "This is my own device": accept its files without asking. */
  own?: boolean;
  /** Paired with an invite: the other person isn't in the same place. */
  remote?: boolean;
}

/** The invite this device made, to pair with someone on another network. */
export interface Invite {
  code: string;
  expires: number;
}

export type Choosing = { paths: string[]; text?: undefined } | { text: true; paths?: undefined };

export interface Confirm {
  title: string;
  text: string;
  ok: string;
  resolve: (ok: boolean) => void;
}

type Clip = { kind: "files" | "image"; paths: string[] } | { kind: "text"; paths?: undefined };

// ───────────────────────── state ─────────────────────────

export const state = {
  info: null as AppInfo | null,
  devices: [] as Device[],
  transfers: new Map<string, Transfer>(),
  sendPaths: new Map<string, { device: string; paths: string[] }>(), // for "Try again"
  sendGen: new Map<string, number>(), // transfer id -> number of the latest attempt
  incoming: [] as TransferInfo[], // offers awaiting a decision ("ask before receiving")
  pair: null as Pairing | null,
  cancelledPairs: new Set<string>(), // peers whose pairing was cancelled while connecting
  farOpen: false, // the "Pair with someone far away" dialog
  invite: null as Invite | null,
  inviteError: null as string | null,
  choosing: null as Choosing | null, // waiting for "send to which device?"
  confirm: null as Confirm | null,
  text: null as { title: string; body: string } | null, // received text that wasn't copied
  settingsOpen: false,
  removeOpen: false, // "Remove Sharere from this computer?"
  askName: false,
  update: null as { version: string; installing: boolean } | null,
  fatal: null as string | null,
  retrying: false,
  dragging: false,
  dropTarget: null as string | null,
  replaying: false,
  startedAt: Date.now(),
  now: Date.now(),
};

let version = 0;
const listeners = new Set<() => void>();

/** Tells React the state changed. Batched into one render per task. */
let queued = false;
export function changed() {
  if (queued) return;
  queued = true;
  queueMicrotask(() => {
    queued = false;
    version++;
    for (const l of listeners) l();
  });
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

/** Re-renders the calling component whenever the state changes. */
export function useStore() {
  useSyncExternalStore(subscribe, () => version);
  return state;
}

export function showError(msg: string) {
  toast.error(msg, { duration: 8000 });
}

export function showInfo(msg: string) {
  toast(msg, { duration: 4500 });
}

/** In-app confirmation (window.confirm doesn't work inside the app window). */
export function ask(title: string, text: string, ok = "OK"): Promise<boolean> {
  return new Promise((resolve) => {
    state.confirm?.resolve(false);
    state.confirm = {
      title, text, ok,
      resolve: (v) => { state.confirm = null; changed(); resolve(v); },
    };
    changed();
  });
}

// ───────────────────────── devices ─────────────────────────

/** Online, but its Sharere can't receive from this one (another version). */
export const needsUpdate = (d: Device) => d.online && d.compatible === false;

export const myDevices = () => state.devices.filter((d) => d.paired)
  .sort((a, b) => (Number(b.online) - Number(a.online)) || a.name.localeCompare(b.name));
export const nearbyDevices = () => state.devices.filter((d) => !d.paired && d.online);

/** Nothing seen for a while: show tips for finding the other laptop. */
export const showHelp = () => !!state.info && !state.devices.some((d) => d.online)
  && state.now - state.startedAt > 8000;

function setDevices(devices: Device[]) {
  state.devices = devices;
  changed();
}

export async function sendFilesTo(d: Device, folders: boolean) {
  try {
    const paths = await invoke<string[]>("pick", { folders });
    if (paths.length) startSend(d.id, paths);
  } catch (e) { showError(errText(e)); }
}

export async function sendCopiedTo(d: Device) {
  try {
    sendClipboard(d.id, await invoke<Clip>("clipboard_contents"));
  } catch (e) { showError(errText(e)); }
}

export async function forget(d: Device) {
  try {
    if (await ask(`Forget “${d.name}”?`, "It won't be able to send you files until you pair again.", "Forget")) {
      await invoke("forget", { id: d.id });
      showInfo(`Forgot ${d.name}`);
    }
  } catch (e) { showError(errText(e)); }
}

/** Whether files from a paired device are accepted without asking. */
export async function setAutoAccept(id: string, on: boolean, name?: string) {
  const d = state.devices.find((x) => x.id === id);
  const who = name ?? d?.name ?? "this device";
  const flip = (v: boolean) => {
    state.devices = state.devices.map((x) => (x.id === id ? { ...x, auto_accept: v } : x));
    changed();
  };
  flip(on);
  try {
    await invoke("set_auto_accept", { id, on });
    showInfo(!on ? `Sharere will ask before accepting files from ${who}.`
      : state.info?.settings.ask_before_receiving
        ? `Saved. Sharere still asks for files from ${who}, because “Ask before receiving” is on.`
        : `Files from ${who} will be accepted without asking.`);
  } catch (e) {
    flip(!on);
    showError(errText(e));
  }
}

// ───────────────────────── sending ─────────────────────────

/** A row for a send we just started, before the app reports it. */
function addPendingRow(id: string, device: Device, names: string[], text = false) {
  state.transfers.set(id, {
    id, direction: "send", peer: device.id, peer_name: device.name,
    files: text ? 0 : names.length, folders: 0, names, has_text: text,
    total_bytes: 0, done: 0, status: "active", message: "", samples: [], savedTo: [],
  });
  changed();
}

function sendRejected(id: string, e: unknown) {
  const t = state.transfers.get(id);
  // If the app already reported the end of this transfer, keep that.
  if (t && t.status === "active") finish(id, "failed", errText(e));
  else if (!t) showError(errText(e));
}

function canSendTo(deviceId: string) {
  const dev = state.devices.find((d) => d.id === deviceId);
  if (!dev || !dev.paired) { showError("Pair with this device first."); return null; }
  if (!dev.online) { showError(`${dev.name} is offline. Make sure it's on and on the same Wi-Fi.`); return null; }
  if (needsUpdate(dev)) {
    showError(`${dev.name} has Sharere ${dev.version}, which can't receive from this version (${state.info?.version ?? "?"}). Update Sharere on the older device.`);
    return null;
  }
  return dev;
}

export function startSend(deviceId: string, paths: string[], resumeId: string | null = null) {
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

export function retry(t: Transfer) {
  const r = state.sendPaths.get(t.id);
  // Resumes: the same id lets the receiver keep what it already has.
  if (r) startSend(r.device, r.paths, t.id);
}

export const cancelTransfer = (id: string) => { invoke("cancel", { id }).catch(() => {}); };

export const reveal = (path: string) => { invoke("reveal", { path }).catch((e) => showError(errText(e))); };

export function clearFinished() {
  for (const [id, t] of state.transfers) if (t.status !== "active") state.transfers.delete(id);
  changed();
}

/** Sends what's on the clipboard (from `clipboard_contents`): copied files
 *  or a saved image like any files, text as a message. */
function sendClipboard(deviceId: string, c: Clip) {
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
export async function pasteToSend() {
  let c: Clip;
  try {
    c = await invoke<Clip>("clipboard_contents");
  } catch (e) {
    return showError(errText(e));
  }
  const online = state.devices.filter((d) => d.paired && d.online && d.compatible !== false);
  if (online.length === 1) sendClipboard(online[0].id, c);
  else chooseDevice(c.kind === "text" ? { text: true } : { paths: c.paths });
}

// ───────────────────────── choose device (Send with Sharere) ─────────────────────────

function chooseDevice(what: Choosing) {
  state.choosing = what;
  changed();
}

export function chooseTarget(d: Device) {
  const what = state.choosing;
  closeChooser();
  if (!what) return;
  sendClipboard(d.id, what.text ? { kind: "text" } : { kind: "files", paths: what.paths });
}

export function closeChooser() {
  state.choosing = null;
  changed();
}

async function takePendingPaths() {
  const paths = await invoke<string[]>("take_pending_paths").catch(() => [] as string[]);
  if (!paths.length) return;
  // Windows starts Sharere once per selected item ("Send with Sharere"):
  // collect them into the question that's already open.
  const open = state.choosing?.paths ?? [];
  chooseDevice({ paths: [...open, ...paths.filter((p) => !open.includes(p))] });
}

/** Files picked in the tray's "Send files to ▸". */
async function takePendingSends() {
  const sends = await invoke<{ device: string; paths: string[] }[]>("take_pending_sends").catch(() => []);
  for (const s of sends) startSend(s.device, s.paths);
}

// ───────────────────────── transfers ─────────────────────────

function onStarted(t: TransferInfo) {
  const existing = state.transfers.get(t.id);
  state.transfers.set(t.id, {
    ...t, done: existing?.done || 0, status: "active", message: "",
    samples: [], savedTo: [],
  });
  changed();
}

/** Sender: the connection dropped and Sharere is reconnecting to resume. */
function onReconnecting(id: string) {
  const t = state.transfers.get(id);
  if (!t || t.status !== "active") return;
  t.reconnecting = true;
  t.slow = null;
  t.samples = []; // no speed or time left while nothing moves
  changed();
}

/** Why the transfer is slow: `here` measured on this computer, `there`
 *  reported by the other one (sending side). Both null: not slow any more. */
function onSlow({ id, here, there }: { id: string; here: SlowReason; there: SlowReason }) {
  const t = state.transfers.get(id);
  if (!t) return;
  t.slow = here || there ? { here, there } : null;
  changed();
}

function onPath({ id, path }: { id: string; path: Path }) {
  const t = state.transfers.get(id);
  if (!t) return;
  t.path = path;
  t.reconnecting = false; // connected, or there would be no route
  changed();
}

function onProgress(id: string, done: number, total: number) {
  const t = state.transfers.get(id);
  if (!t) return;
  if (t.reconnecting && done > t.done) t.reconnecting = false;
  const now = performance.now();
  t.samples.push([now, done]);
  while (t.samples.length > 2 && now - t.samples[0][0] > 3000) t.samples.shift();
  t.done = done;
  t.total_bytes = total;
  changed();
}

function finish(id: string, status: Status, message = "", savedTo: string[] = []) {
  const t = state.transfers.get(id);
  if (!t) {
    // A receive that failed before it started (e.g. not enough space).
    if (status === "failed" && message) showError(`A transfer couldn't be received: ${message}`);
    return;
  }
  t.status = status;
  t.message = message;
  t.savedTo = savedTo;
  t.slow = null;
  if (status === "done") t.done = t.total_bytes;
  changed();
}

/** The app restarted its network side: anything running has stopped. */
export function onRestarted() {
  for (const t of state.transfers.values()) {
    if (t.status === "active") { t.status = "failed"; t.message = "Interrupted when Sharere restarted — try again."; }
  }
  state.incoming = [];
  state.invite = null; // invites don't survive a restart
  changed();
}

// ───────────────────────── pairing ─────────────────────────

export const startPairing = (device: Device) =>
  runPairing(device.id, device.name, false, () => invoke("pair", { id: device.id }));

/** Shows the pairing dialog while `run` pairs with `id`. */
async function runPairing(id: string, name: string, remote: boolean, run: () => Promise<unknown>) {
  state.cancelledPairs.delete(id);
  state.pair = { peer: id, name, phase: "connecting", remote };
  changed();
  try {
    const dev = (await run()) as { name?: string } | null;
    if (state.pair && state.pair.peer === id) { state.pair = null; changed(); }
    showInfo(`Paired with ${(remote && dev?.name) || name}. Drag files onto it to send.`);
  } catch (e) {
    if (state.pair && state.pair.peer === id) {
      state.pair = { ...state.pair, phase: "error", error: errText(e) };
      changed();
    }
  } finally {
    // A cancel that never met a code must not decline the next request.
    state.cancelledPairs.delete(id);
  }
}

// Pairing with someone on another network: one person makes an invite and
// sends it, the other pastes it. Then both compare the code as usual.

export const INVITE_VALID_MS = 10 * 60 * 1000;

/** Counts changes to the invite, so a late answer doesn't undo one. */
let inviteChanges = 0;

export function openFar() {
  state.farOpen = true;
  state.inviteError = null;
  if (state.invite && state.invite.expires <= Date.now()) state.invite = null;
  changed();
}

/** Closing the dialog keeps the invite working: the user may close it to
 *  go and send the code. Only "Cancel invite" stops it. */
export function closeFar() {
  state.farOpen = false;
  changed();
}

export async function createInvite() {
  // From before asking, so the time shown never outlasts the invite.
  const expires = Date.now() + INVITE_VALID_MS;
  state.inviteError = null;
  try {
    const code = await invoke<string>("create_invite");
    state.invite = { code, expires };
    inviteChanges++;
  } catch (e) {
    state.inviteError = errText(e);
  }
  changed();
}

export function cancelInvite() {
  inviteChanges++;
  state.invite = null;
  invoke("cancel_invite").catch(() => {});
  changed();
}

export async function copyInvite() {
  try {
    await invoke("copy_text", { text: state.invite?.code ?? "" });
    showInfo("Invite copied. Send it to the person you want to pair with.");
  } catch {
    showError("Couldn't copy — select the invite and copy it yourself.");
  }
}

/** Pairs with the person who sent `text`. False if it isn't an invite. */
export async function joinInvite(text: string) {
  state.inviteError = null;
  let id: string;
  try {
    id = await invoke<string>("invite_device", { invite: text });
  } catch (e) {
    state.inviteError = errText(e);
    changed();
    return false;
  }
  state.farOpen = false;
  runPairing(id, "the other person", true, () => invoke("join_invite", { invite: text }));
  return true;
}

/** Someone used this device's invite; the code to compare comes next. */
function onInviteUsed() {
  inviteChanges++;
  state.invite = null;
  state.farOpen = false;
  changed();
}

function onPairCode(ev: { pair_id: string; peer: string; peer_name: string; code: string; remote?: boolean }) {
  // The user cancelled this pairing while it was still connecting.
  if (state.cancelledPairs.has(ev.peer)) {
    state.cancelledPairs.delete(ev.peer);
    invoke("confirm_pair", { pair: ev.pair_id, accept: false });
    return;
  }
  if (state.pair && state.pair.peer === ev.peer) {
    const name = state.pair.remote ? ev.peer_name : state.pair.name; // unknown until now
    state.pair = { ...state.pair, name, pairId: ev.pair_id, code: ev.code, phase: "confirm" };
  } else if (state.pair && state.pair.phase !== "error") {
    // Already busy with another pairing: refuse the newcomer.
    invoke("confirm_pair", { pair: ev.pair_id, accept: false });
    return;
  } else {
    state.pair = { peer: ev.peer, name: ev.peer_name, pairId: ev.pair_id, code: ev.code, phase: "confirm", incoming: true,
      remote: !!ev.remote };
  }
  changed();
}

function onPairFinished(ev: { pair_id: string; success: boolean; error?: string }) {
  if (!state.pair || state.pair.pairId !== ev.pair_id) return;
  if (ev.success) {
    const name = state.pair.name;
    state.pair = null;
    showInfo(`Paired with ${name}.`);
  } else {
    state.pair = { ...state.pair, phase: "error", error: ev.error || "Pairing didn't complete." };
  }
  changed();
}

export function setPairOwn(own: boolean) {
  if (!state.pair) return;
  state.pair = { ...state.pair, own };
  changed();
}

export function confirmPair() {
  const p = state.pair;
  if (!p || !p.pairId) return;
  invoke("confirm_pair", { pair: p.pairId, accept: true, own: !!p.own });
  state.pair = { ...p, phase: "waiting" };
  changed();
}

export function cancelPair() {
  const p = state.pair;
  if (p) {
    if (p.pairId && p.phase === "confirm") invoke("confirm_pair", { pair: p.pairId, accept: false });
    // Still connecting: decline the code as soon as it arrives.
    if (p.phase === "connecting") state.cancelledPairs.add(p.peer);
  }
  state.pair = null;
  changed();
}

// ───────────────────────── incoming (ask mode) ─────────────────────────

function queueIncoming(t: TransferInfo) {
  const i = state.incoming.findIndex((x) => x.id === t.id);
  if (i >= 0) state.incoming[i] = t; else state.incoming.push(t);
  changed();
}

/** `always`: also accept this device's future files without asking. */
export function answerIncoming(accept: boolean, always = false) {
  const t = state.incoming.shift();
  if (t) {
    // Saved first, so the next offer from this device doesn't ask.
    const saved = accept && always ? setAutoAccept(t.peer, true, t.peer_name) : Promise.resolve();
    saved.then(() => invoke("respond", { id: t.id, accept })).catch(() => {});
  }
  changed();
}

function dropIncoming(id: string) {
  const before = state.incoming.length;
  state.incoming = state.incoming.filter((t) => t.id !== id);
  if (state.incoming.length !== before) changed();
}

// ───────────────────────── received text ─────────────────────────

function onText({ id, from, text, copied }: { id: string; from: string; text: string; copied: boolean }) {
  const t = state.transfers.get(id);
  if (t) { t.copied = copied; changed(); }
  if (copied) {
    if (!state.replaying) showInfo(`Text from ${from} copied to your clipboard`);
    return;
  }
  // Couldn't copy it automatically: show it so it isn't lost, keeping any
  // earlier text that is still on screen.
  state.text = state.text?.body
    ? { title: "Texts received", body: `${state.text.body}\n\n— from ${from} —\n${text}` }
    : { title: `Text from ${from}`, body: text };
  changed();
}

export function closeText() {
  state.text = null;
  changed();
}

export async function copyText() {
  try {
    await invoke("copy_text", { text: state.text?.body ?? "" });
    closeText();
    showInfo("Copied");
  } catch {
    showError("Couldn't copy — select the text and copy it yourself.");
  }
}

function onSkipped({ transfer, items }: { transfer: string; items: { path: string; reason: string }[] }) {
  const n = items.length;
  const examples = items.slice(0, 3).map((i) => `${baseName(i.path)} (${i.reason})`).join("; ");
  showError(`${n} item${n === 1 ? " was" : "s were"} left out: ${examples}${n > 3 ? "; …" : ""}`);
  const t = state.transfers.get(transfer);
  if (t) t.skipped = n;
}

// ───────────────────────── settings ─────────────────────────

export async function openSettings() {
  try {
    state.info = await invoke<AppInfo>("app_info");
  } catch (e) {
    return showError(errText(e));
  }
  state.settingsOpen = true;
  changed();
}

export function closeSettings() {
  state.settingsOpen = false;
  changed();
}

/** Returns true when saved (the dialog can close). */
export async function saveSettings(settings: Settings, autostart: boolean) {
  const info = state.info!;
  const restarts = settings.visible !== info.settings.visible
    || (settings.internet ?? true) !== (info.settings.internet ?? true);
  const busy = [...state.transfers.values()].some((t) => t.status === "active");
  if (restarts && busy && !(await ask("Stop running transfers?", "Changing visibility or sending over the internet restarts Sharere's network connection, which stops transfers in progress. Stopped sends can be sent again and continue where they left off.", "Continue"))) {
    return false;
  }
  try {
    await invoke("save_settings", { settings });
    if (autostart !== info.autostart) await invoke("set_autostart", { enabled: autostart });
    closeSettings();
    await refreshInfo();
    showInfo("Settings saved");
    return true;
  } catch (e) {
    showError(errText(e));
    return false;
  }
}

export const chooseFolder = () => invoke<string | null>("choose_folder").catch(() => null);
export const openDownloads = () => { invoke("open_downloads").catch((e) => showError(errText(e))); };
export const openLogs = () => { invoke("open_logs").catch((e) => showError(errText(e))); };

export async function copyDiagnostics() {
  try {
    await invoke("copy_text", { text: await invoke<string>("diagnostics") });
    showInfo("Diagnostics copied. They include device names and network addresses, so share them only with someone helping you.");
  } catch (e) { showError(`Couldn't copy diagnostics: ${errText(e)}`); }
}

export async function quit() {
  if (await ask("Quit Sharere?", "Your devices won't be able to send you files until you open it again.", "Quit")) invoke("quit");
}

export function openRemove() {
  state.settingsOpen = false;
  state.removeOpen = true;
  changed();
}

export function closeRemove() {
  state.removeOpen = false;
  changed();
}

/** Sharere quits when this worked. */
let removing = false;
export async function removeApp(withData: boolean) {
  if (removing) return; // a double-click must not start twice
  removing = true;
  try {
    await invoke("remove_app", { withData });
  } catch (e) {
    removing = false;
    closeRemove();
    showError(errText(e));
  }
}

async function refreshInfo() {
  state.info = await invoke<AppInfo>("app_info");
  state.fatal = null;
  changed();
}

/** First launch: what should other devices call this one? */
export async function saveName(raw: string) {
  const name = raw.trim();
  if (!name || !state.info) return;
  try {
    await invoke("save_settings", { settings: { ...state.info.settings, device_name: name } });
    state.askName = false;
    await refreshInfo();
  } catch (e) {
    showError(errText(e));
  }
}

let askedForName = false;
function askForName() {
  if (askedForName || state.info?.settings?.name_confirmed !== false) return;
  askedForName = true;
  state.askName = true;
  changed();
}

// ───────────────────────── updates ─────────────────────────

const UPDATE_EVERY = 6 * 60 * 60 * 1000;

/** Looks for a newer Sharere; `quiet` skips messages when there's none. */
export async function checkUpdate(quiet = true) {
  let update: { version: string } | null = null;
  try {
    update = await invoke("check_update");
  } catch (e) {
    if (!quiet) showError(`Couldn't check for updates: ${errText(e)}`);
    return;
  }
  if (!update) {
    if (!quiet) showInfo(`Sharere ${state.info?.version ?? ""} is the latest version.`);
    return;
  }
  if (!state.update?.installing) state.update = { version: update.version, installing: false };
  changed();
}

let installing = false;
export async function installUpdate() {
  if (installing) return; // also while the question below is open
  installing = true;
  const busy = [...state.transfers.values()].some((t) => t.status === "active");
  if (busy && !(await ask("Stop running transfers?", "Updating restarts Sharere, which stops transfers in progress. They can be resumed afterwards.", "Update"))) {
    installing = false;
    return;
  }
  if (state.update) state.update = { ...state.update, installing: true };
  changed();
  try {
    await invoke("install_update"); // restarts the app when done
  } catch (e) {
    installing = false;
    state.update = null;
    changed();
    showError(errText(e));
  }
}

export function dismissUpdate() {
  state.update = null;
  changed();
}

// ───────────────────────── startup ─────────────────────────

function showFatal(msg: string) {
  state.fatal = msg;
  changed();
}

export async function retryStart() {
  if (state.retrying) return; // a double-click must not start twice
  state.retrying = true;
  changed();
  try {
    await invoke("retry_start");
    state.fatal = null;
    await loadState();
  } catch (e) {
    showFatal(errText(e));
  } finally {
    state.retrying = false;
    changed();
  }
}

export const quitNow = () => { invoke("quit"); };

/**
 * The window is destroyed when it's closed (to free its memory) and created
 * again when opened: rebuild the transfer list and open questions from what
 * the app recorded meanwhile. Once per window.
 */
let replayed = false;
async function replayJournal() {
  if (replayed) return;
  replayed = true;
  const entries = await invoke<{ channel: string; payload: any }[]>("journal").catch(() => []);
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

let updatesScheduled = false;
export async function loadState() {
  await refreshInfo();
  askForName();
  await replayJournal();
  if (!updatesScheduled) {
    updatesScheduled = true;
    timers.push(setTimeout(() => checkUpdate(), 5000));
    timers.push(setInterval(() => checkUpdate(), UPDATE_EVERY));
  }
  // An invite made before this window was opened still works.
  const before = inviteChanges;
  const open = await invoke<{ code: string; ms_left: number } | null>("open_invite").catch(() => null);
  // Unless one was made, used or cancelled while we asked.
  if (before === inviteChanges) state.invite = open ? { code: open.code, expires: Date.now() + open.ms_left } : null;
  setDevices(await invoke<Device[]>("list_devices"));
  for (const t of await invoke<TransferInfo[]>("pending_offers").catch(() => [])) queueIncoming(t);
  await takePendingPaths();
  await takePendingSends();
}

function onEvent(ev: any) {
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
    case "path": onPath(ev); break;
    case "interrupted": {
      const t = state.transfers.get(ev.id);
      if (t) finish(ev.id, "interrupted", `Connection lost. It continues if ${t.peer_name} sends it again.`);
      break;
    }
    case "failed": dropIncoming(ev.id); finish(ev.id, "failed", ev.error); break;
    case "incoming": queueIncoming(ev.transfer); break;
    case "pair_code": onPairCode(ev); break;
    case "pair_finished": onPairFinished(ev); break;
    case "invite_used": onInviteUsed(); break;
  }
}

// ───────────────────────── drag and drop ─────────────────────────

function deviceAt(pos?: { x: number; y: number }) {
  if (!pos) return null;
  // Windows reports physical pixels; macOS and Linux report the same
  // logical coordinates the page uses.
  const r = state.info?.os === "windows" ? (window.devicePixelRatio || 1) : 1;
  const el = document.elementFromPoint(pos.x / r, pos.y / r);
  const id = el?.closest<HTMLElement>("[data-device-id]")?.dataset.deviceId;
  return id ? state.devices.find((d) => d.id === id) ?? null : null;
}

function onDrag(p: DragDropPayload) {
  if (p.type === "enter" || p.type === "over") {
    const d = deviceAt(p.position);
    const target = d && d.paired && d.online ? d.id : null;
    if (!state.dragging || state.dropTarget !== target) {
      state.dragging = true;
      state.dropTarget = target;
      changed();
    }
  } else if (p.type === "drop") {
    const device = deviceAt(p.position);
    state.dragging = false;
    state.dropTarget = null;
    changed();
    if (!p.paths || !p.paths.length) return;
    if (device && device.paired) startSend(device.id, p.paths);
    else if (state.devices.some((d) => d.paired && d.online)) showInfo("Drop the files onto one of your devices.");
    else showError("None of your devices are online right now.");
  } else {
    state.dragging = false;
    state.dropTarget = null;
    changed();
  }
}

/** Paste to send, unless typing in a field or a dialog is open. */
function onKeyDown(e: KeyboardEvent) {
  const target = e.target as Element | null;
  const typing = target?.closest?.("input, textarea, [contenteditable]");
  const dialogOpen = document.querySelector('[role="dialog"], [role="alertdialog"]');
  if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "v" && !typing && !dialogOpen) {
    e.preventDefault();
    pasteToSend();
  }
}

let started = false;
const timers: ReturnType<typeof setInterval>[] = [];

/** Stops listening and timers (tests boot several windows in one page). */
export function dispose() {
  document.removeEventListener("keydown", onKeyDown);
  timers.splice(0).forEach(clearInterval);
}

export async function init() {
  if (started) return;
  started = true;
  document.addEventListener("keydown", onKeyDown);
  await listen("sharere://event", onEvent);
  await listen("sharere://devices", setDevices);
  await listen("sharere://text", onText);
  await listen("sharere://skipped", onSkipped);
  await listen("sharere://send-to", () => takePendingSends());
  await listen("sharere://send-request", () => takePendingPaths());
  await listen("sharere://fatal", showFatal);
  await listen("sharere://restarted", onRestarted);
  await listen("sharere://ready", () => loadState().catch(() => {}));
  await onDragDrop(onDrag);
  // Re-render only when the "can't see your other laptop?" tips appear or go.
  timers.push(setInterval(() => {
    const before = showHelp();
    state.now = Date.now();
    if (showHelp() !== before) changed();
  }, 2000));

  // The app may have started (or failed) before we were listening.
  for (;;) {
    try {
      if (await invoke<boolean>("startup_status")) { await loadState(); break; }
    } catch (e) {
      showFatal(errText(e));
      break;
    }
    await new Promise((r) => setTimeout(r, 300));
  }
}

export { describe };
