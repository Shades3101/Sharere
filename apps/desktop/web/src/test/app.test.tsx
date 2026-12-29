// The window's checks, against the fake backend in mock.ts. Each test boots
// a fresh copy of the window (the store is a module singleton).

import { afterEach, expect, test, vi } from "vitest";
import { installMock, type Scenario } from "./mock";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function boot(scenario: Scenario) {
  vi.resetModules();
  document.body.innerHTML = '<div id="root"></div>';
  const m = installMock(scenario);
  const rtl = await import("@testing-library/react");
  const store = await import("@/lib/store");
  const { default: App } = await import("@/App");
  current = { dispose: store.dispose, cleanup: rtl.cleanup };
  rtl.render(<App />, { container: document.getElementById("root")! });
  store.init();
  await sleep(300);
  const act = rtl.act;
  /** Runs `fn`, then lets React and pending promises settle. */
  const step = async (fn: () => unknown = () => {}, ms = 60) => {
    await act(async () => { await fn(); await sleep(ms); });
  };
  const row = (id: string) => document.querySelector<HTMLElement>(`[data-transfer-id="${id}"]`);
  const button = (root: ParentNode | null, text: string) =>
    [...(root?.querySelectorAll("button") ?? [])].find((b) => b.textContent?.trim() === text) as HTMLButtonElement | undefined;
  const dialog = (title: string) =>
    [...document.querySelectorAll<HTMLElement>('[role="dialog"], [role="alertdialog"]')]
      .find((d) => d.textContent?.includes(title)) ?? null;
  const toasts = () => [...document.querySelectorAll("[data-sonner-toast]")].map((t) => t.textContent ?? "");
  return { m, store, rtl, step, row, button, dialog, toasts };
}

let current: { dispose: () => void; cleanup: () => void } | null = null;
afterEach(() => {
  current?.dispose();
  current?.cleanup();
  current = null;
});

test("startup failure offers Try again and Quit, and retries once", async () => {
  const { m, step, button } = await boot("fatal");
  const banner = () => document.querySelector('[data-banner="fatal"]');
  expect(banner()?.textContent).toContain("data folder in use");
  const again = button(banner(), "Try again")!;
  expect(button(banner(), "Quit Sharere")).toBeTruthy();
  await step(() => { again.click(); again.click(); }, 300); // double-click
  expect(m.count("retry_start")).toBe(1);
  expect(banner()).toBeNull();
});

test("a reopened window rebuilds what happened while it was closed", async () => {
  const { m, store, step, row, button, dialog, toasts } = await boot("reopen");
  const r1 = store.state.transfers.get("r1"), s1 = store.state.transfers.get("s1");
  expect(r1?.status).toBe("done");
  expect(s1).toMatchObject({ status: "failed", done: 40, message: "connection lost" });

  const retry = button(row("s1"), "Try again");
  expect(retry).toBeTruthy();
  await step(() => retry!.click());
  const again = m.pendingSends.at(-1)!;
  expect(again.args).toMatchObject({ paths: ["/x/report.pdf"], transfer: "s1" });

  expect(dialog("Pair with Other Mac")?.textContent).toContain("654 321");
  expect(toasts().some((t) => t.includes("old text"))).toBe(false);
  await step(() => store.loadState());
  expect(m.count("journal")).toBe(1);
  expect([...store.state.transfers.keys()].filter((k) => k === "r1")).toHaveLength(1);
});

test("first launch asks for a name once and saves it trimmed", async () => {
  const { m, store, rtl, step, dialog, button } = await boot("welcome");
  const input = () => document.getElementById("name-input") as HTMLInputElement | null;
  expect(dialog("Welcome to Sharere")).toBeTruthy();
  expect(input()?.value).toBe("Me");
  await step(() => rtl.fireEvent.change(input()!, { target: { value: "  Kitchen laptop " } }));
  await step(() => button(dialog("Welcome to Sharere"), "Continue")!.click(), 200);
  const saved = m.calls.filter(([c]) => c === "save_settings").map(([, a]) => a.settings.device_name);
  expect(saved).toEqual(["Kitchen laptop"]);
  expect(dialog("Welcome to Sharere")).toBeNull();
  await step(() => store.loadState());
  expect(dialog("Welcome to Sharere")).toBeNull();
  expect(m.count("save_settings")).toBe(1);
});

test("the main window's behaviour", async () => {
  const { m, store, rtl, step, row, button, dialog, toasts } = await boot("");
  expect(dialog("Welcome to Sharere")).toBeNull(); // name already confirmed

  // 1. A late failure from an older attempt doesn't mark the retry failed.
  await step(() => store.startSend("aa11", ["/x/big.bin"]));
  const id = m.pendingSends[0].args.transfer;
  await step(() => store.onRestarted()); // network side restarted
  expect(store.state.transfers.get(id)?.status).toBe("failed");
  await step(() => store.startSend("aa11", ["/x/big.bin"], id)); // user clicks Try again
  await step(() => m.pendingSends[0].reject("couldn't reach the device")); // the OLD attempt fails late
  expect(store.state.transfers.get(id)?.status).toBe("active");
  await step(() => m.pendingSends[1].reject("real failure"));
  expect(store.state.transfers.get(id)?.status).toBe("failed");

  // 2. A double-click on Try again doesn't cancel the retry.
  const actions = () => row(id)!.querySelector('[data-part="actions"]')!;
  let btn = actions().querySelector("button")!;
  expect(btn.textContent).toBe("Try again");
  await step(() => btn.click(), 120); // button swaps to Cancel
  btn = actions().querySelector("button")!;
  const cancelsBefore = m.count("cancel");
  expect(btn.textContent).toBe("Cancel");
  await step(() => btn.click()); // second half of the double-click
  expect(m.count("cancel")).toBe(cancelsBefore);
  await step(() => {}, 700);
  await step(() => actions().querySelector("button")!.click());
  expect(m.count("cancel")).toBe(cancelsBefore + 1);

  // 3. A pairing cancelled while connecting, that fails before a code,
  //    doesn't auto-decline the next request from that device.
  await step(() => { store.startPairing(store.state.devices.find((d) => d.id === "cc33")!); });
  await step(() => button(dialog("Pair with Other Mac"), "Cancel")!.click()); // while "Contacting…"
  await step(() => m.pairReply!.reject("the other device didn't answer"));
  const declines = () => m.calls.filter(([c, a]) => c === "confirm_pair" && a?.accept === false).length;
  const declinesBefore = declines();
  await step(() => m.emit("sharere://event", { type: "pair_code", pair_id: "p2", peer: "cc33", peer_name: "Other Mac", code: "123456" }));
  expect(declines()).toBe(declinesBefore);
  expect(dialog("Pair with Other Mac")?.textContent).toContain("123 456");
  await step(() => store.cancelPair());

  // 4. Received text that couldn't be copied is labelled correctly, and a
  //    second one doesn't replace the first.
  const tt = (tid: string) => ({ id: tid, direction: "receive", peer: "aa11", peer_name: "Work PC", files: 0, folders: 0, total_bytes: 0, names: [], has_text: true });
  await step(() => {
    for (const t of ["t1", "t2"]) {
      m.emit("sharere://event", { type: "started", transfer: tt(t) });
      m.emit("sharere://text", { id: t, from: "Work PC", text: t === "t1" ? "first text" : "second text", copied: false });
      m.emit("sharere://event", { type: "completed", id: t, saved_to: [] });
    }
  }, 120);
  expect(row("t1")!.querySelector('[data-part="sub"]')!.textContent).toBe("Received");
  const body = (screenRoot().querySelector('textarea[aria-label="Received text"]') as HTMLTextAreaElement).value;
  expect(body).toContain("first text");
  expect(body).toContain("second text");
  await step(() => store.closeText());

  // 5. A paired device whose Sharere can't receive from this version says
  //    so, and sending to it is refused before anything starts.
  const old = document.querySelector('[data-device-id="dd44"]');
  expect(old?.textContent).toContain("Needs update");
  const sendsBefore = m.pendingSends.length;
  let refused = true;
  await step(() => { refused = store.startSend("dd44", ["/x/a.txt"]) === false; });
  expect(refused).toBe(true);
  expect(m.pendingSends.length).toBe(sendsBefore);

  // 6. A slow transfer says why, for each side, and stops saying it once
  //    it's fast again or finished.
  const st = { id: "s9", direction: "send", peer: "aa11", peer_name: "Acer", files: 1, folders: 0, total_bytes: 7e9, names: ["big.mkv"], has_text: false };
  const why = () => row("s9")!.querySelector('[data-part="why"]')?.textContent ?? "";
  await step(() => {
    m.emit("sharere://event", { type: "started", transfer: st });
    m.emit("sharere://event", { type: "progress", id: "s9", done: 1e8, total: 7e9 });
    m.emit("sharere://event", { type: "slow", id: "s9", here: null, there: { other_traffic: { kb_per_s: 1300 } } });
  }, 120);
  expect(why().startsWith("Other apps on Acer are using the network (1.3 MB/s).")).toBe(true);
  await step(() => m.emit("sharere://event", { type: "slow", id: "s9", here: { congested: { delay_ms: 650 } }, there: { weak_wifi: { link_mbps: 54 } } }), 120);
  expect(why()).toContain("Acer's Wi-Fi link is slow (54 Mbit/s)");
  expect(why()).toContain("650 ms");
  await step(() => m.emit("sharere://event", { type: "slow", id: "s9", here: null, there: null }), 120);
  expect(why()).toBe("");
  await step(() => {
    m.emit("sharere://event", { type: "slow", id: "s9", here: { weak_wifi: { link_mbps: 30 } }, there: null });
    m.emit("sharere://event", { type: "completed", id: "s9", saved_to: [] });
  }, 120);
  expect(why()).toBe("");

  // 7. An available update shows a banner; installing it is asked for once.
  m.offerUpdate = true;
  await step(() => store.checkUpdate());
  const banner = document.querySelector('[data-banner="update"]');
  expect(banner?.textContent).toContain("9.9.9");
  const install = button(banner, "Update and restart")!;
  await step(() => { install.click(); install.click(); });
  // A transfer from the checks above is still running, so it asks first.
  const confirm = dialog("Stop running transfers?");
  expect(confirm).toBeTruthy();
  expect(m.count("install_update")).toBe(0);
  await step(() => button(confirm, "Update")!.click());
  expect(m.count("install_update")).toBe(1);
  expect(button(document.querySelector('[data-banner="update"]'), "Update and restart")!.disabled).toBe(true);

  // 8. Copy diagnostics (in Settings) puts the report on the clipboard.
  await step(() => store.openSettings(), 100);
  await step(() => button(dialog("Settings"), "Copy diagnostics")!.click(), 100);
  expect(m.copied).toContain("recent log");
  await step(() => store.closeSettings(), 100);
  expect(document.querySelector('[role="dialog"]')).toBeNull();

  // 9. Cmd/Ctrl+V sends what was copied.
  const paste = (target: Element = document.body) =>
    target.dispatchEvent(new KeyboardEvent("keydown", { key: "v", metaKey: true, bubbles: true }));
  m.clip = { kind: "image", paths: ["/data/clipboard/Clipboard image x.png"] };
  let sends = m.pendingSends.length;
  await step(() => paste(), 150);
  const img = m.pendingSends.at(-1)!;
  expect(m.pendingSends.length).toBe(sends + 1); // to the only device that can receive
  expect(img.args.id).toBe("aa11");
  expect(img.args.paths[0].endsWith(".png")).toBe(true);
  m.clip = { kind: "text" };
  await step(() => paste(), 150);
  expect(m.count("send_clipboard")).toBe(1); // copied text goes as a message
  // ⌘V in a text field pastes text, doesn't send.
  sends = m.pendingSends.length;
  const field = document.createElement("input");
  document.body.append(field);
  const askedBefore = m.count("clipboard_contents");
  await step(() => paste(field), 150);
  expect(m.count("clipboard_contents")).toBe(askedBefore);
  expect(m.pendingSends.length).toBe(sends);
  field.remove();
  // An empty clipboard says what to copy.
  m.clip = null;
  await step(() => paste(), 300);
  expect(toasts().some((t) => t.includes("Copy files, an image or some text"))).toBe(true);
  void rtl;
});

const screenRoot = () => document.body;

test("per-device trust: pairing checkbox, incoming Always accept, device toggle", async () => {
  const { m, store, rtl, step, button, dialog } = await boot("");

  // Pairing: the "own device" box starts unchecked and is sent with the answer.
  await step(() => m.emit("sharere://event", { type: "pair_code", pair_id: "p1", peer: "cc33", peer_name: "Other Mac", code: "123456" }));
  const own = () => dialog("Pair with Other Mac")?.querySelector<HTMLInputElement>('[data-testid="pair-own"]');
  expect(own()?.checked).toBe(false);
  await step(() => rtl.fireEvent.click(own()!));
  expect(own()?.checked).toBe(true);
  await step(() => button(dialog("Pair with Other Mac"), "Codes match")!.click());
  expect(m.calls.find(([c]) => c === "confirm_pair")?.[1]).toEqual({ pair: "p1", accept: true, own: true });
  await step(() => store.cancelPair());

  // Incoming: "Always accept" saves first, then accepts.
  await step(() => m.emit("sharere://event", { type: "incoming", transfer: { id: "i1", direction: "receive", peer: "aa11", peer_name: "Work PC", files: 1, folders: 0, total_bytes: 5, names: ["a.txt"], has_text: false } }));
  await step(() => button(dialog("Incoming files"), "Always accept from Work PC")!.click(), 120);
  const order = m.calls.filter(([c]) => c === "set_auto_accept" || c === "respond");
  expect(order).toEqual([["set_auto_accept", { id: "aa11", on: true }], ["respond", { id: "i1", accept: true }]]);
  expect(store.state.devices.find((d) => d.id === "aa11")?.auto_accept).toBe(true);

  // Device menu toggle turns it back off.
  await step(() => store.setAutoAccept("aa11", false));
  expect(m.calls.at(-1)).toEqual(["set_auto_accept", { id: "aa11", on: false }]);
  expect(store.state.devices.find((d) => d.id === "aa11")?.auto_accept).toBe(false);
});

test("files handed over one launch at a time are sent together", async () => {
  const { m, store, step, dialog, button } = await boot("");
  // Windows starts Sharere once per selected item.
  for (const p of ["/x/a.txt", "/x/b.txt", "/x/a.txt"]) {
    m.pendingPaths.push(p);
    await step(() => m.emit("sharere://send-request", null));
  }
  expect(store.state.choosing?.paths).toEqual(["/x/a.txt", "/x/b.txt"]);
  const ask = dialog("Send to which device?");
  expect(ask?.textContent).toContain("2 items selected.");
  await step(() => button(ask, "Work PC")!.click());
  expect(m.pendingSends.at(-1)!.args).toMatchObject({ id: "aa11", paths: ["/x/a.txt", "/x/b.txt"] });
});

test("sending over the internet: path shown, relay sets expectations, setting warns before restarting", async () => {
  const { m, step, row, dialog, button } = await boot("");
  // A device reached through a relay says so.
  await step(() => m.emit("sharere://devices", [
    { id: "aa11", name: "Work PC", os: "windows", paired: true, online: true, addrs: [], version: "0.1.0", path: "relay" },
  ]));
  expect(document.body.textContent).toContain("Online · via relay");

  // A transfer through a relay is honest about speed, also when not "slow".
  const st = { id: "r7", direction: "send", peer: "aa11", peer_name: "Work PC", files: 1, folders: 0, total_bytes: 7e9, names: ["big.mkv"], has_text: false };
  const why = () => row("r7")!.querySelector('[data-part="why"]')?.textContent ?? "";
  await step(() => {
    m.emit("sharere://event", { type: "started", transfer: st });
    m.emit("sharere://event", { type: "progress", id: "r7", done: 1e6, total: 7e9 });
    m.emit("sharere://event", { type: "path", id: "r7", path: "relay" });
  }, 120);
  expect(why()).toContain("relay server");
  // Hole punching found a direct path: the note goes away.
  await step(() => m.emit("sharere://event", { type: "path", id: "r7", path: "direct" }), 120);
  expect(why()).toBe("");

  // Turning it off while a transfer runs asks first.
  const store = await import("@/lib/store");
  let saved: Promise<boolean> | undefined;
  await step(() => { saved = store.saveSettings({ device_name: "Me", download_dir: "/x", ask_before_receiving: false, visible: true, internet: false }, false); });
  const ask = dialog("Stop running transfers?");
  expect(ask?.textContent).toContain("sending over the internet");
  await step(() => button(ask, "Continue")!.click());
  expect(await saved).toBe(true);
  expect(m.calls.find(([c]) => c === "save_settings")?.[1].settings.internet).toBe(false);
});

test("removing Sharere: asks first, keeps the data unless told otherwise, reports a failure", async () => {
  const { m, store, step, button, dialog, toasts } = await boot("");
  const removing = () => dialog("Remove Sharere from this computer?");
  const open = async () => {
    await step(() => store.openSettings());
    await step(() => button(dialog("Settings"), "Remove Sharere from this computer…")!.click());
  };
  await open();
  expect(removing()?.textContent).toContain("moves to the Trash");
  expect(removing()?.textContent).toContain("Files you've received stay");
  await step(() => button(removing(), "Cancel")!.click());
  expect(removing()).toBeNull();
  expect(m.count("remove_app")).toBe(0);

  // The box ticked, then cancelled: not still ticked the next time.
  const box = () => document.querySelector<HTMLInputElement>('[data-testid="remove-data"]')!;
  await open();
  await step(() => box().click());
  expect(box().checked).toBe(true);
  await step(() => button(removing(), "Cancel")!.click());
  m.removeFails = "Couldn't move Sharere to the Trash";
  await open();
  expect(box().checked).toBe(false);
  await step(() => button(removing(), "Remove")!.click());
  expect(m.calls.filter(([c]) => c === "remove_app").at(-1)?.[1]).toEqual({ withData: false });
  expect(removing()).toBeNull();
  expect(toasts().join()).toContain("Couldn't move Sharere to the Trash");

  m.removeFails = null;
  await open();
  await step(() => box().click());
  await step(() => { const b = button(removing(), "Remove")!; b.click(); b.click(); });
  expect(m.count("remove_app")).toBe(2);
  expect(box().disabled).toBe(true); // too late to change it
  expect(m.calls.filter(([c]) => c === "remove_app").at(-1)?.[1]).toEqual({ withData: true });
});

test("removing a Linux package says how to finish", async () => {
  const { m, store, step, button, dialog } = await boot("");
  Object.assign(m.info, { os: "linux", package: true });
  await step(() => store.openSettings());
  await step(() => button(dialog("Settings"), "Remove Sharere from this computer…")!.click());
  expect(dialog("Remove Sharere from this computer?")?.textContent).toContain("sudo apt remove sharere");
});

test("pairing with someone far away: making an invite", async () => {
  const { m, store, step, dialog, button } = await boot("");
  await step(() => button(document, "Pair with someone far away")!.click());
  const far = () => dialog("Pair with someone far away");
  await step(() => button(far(), "Make an invite")!.click());
  const shown = () => document.querySelector<HTMLTextAreaElement>('[aria-label="Your invite"]')?.value;
  expect(shown()).toBe("sharere-invite-abc234");
  await step(() => button(far(), "Copy invite")!.click());
  expect(m.copied).toBe("sharere-invite-abc234");

  // Closing the dialog to go and send it doesn't cancel it.
  await step(() => store.closeFar(), 100);
  expect(m.count("cancel_invite")).toBe(0);
  await step(() => store.openFar());
  expect(shown()).toBe("sharere-invite-abc234");
  expect(m.count("create_invite")).toBe(1);

  // They joined: the code appears, with words for people who are apart.
  await step(() => {
    m.emit("sharere://event", { type: "invite_used", peer: "ff66" });
    m.emit("sharere://event", { type: "pair_code", pair_id: "p7", peer: "ff66", peer_name: "Sam's PC", code: "111222", remote: true });
  }, 100);
  expect(far()).toBeNull();
  const pair = dialog("Pair with Sam's PC");
  expect(pair?.textContent).toContain("111 222");
  expect(pair?.textContent).toContain("on a call or in a message");
  await step(() => button(pair, "Codes match")!.click());
  expect(m.calls.at(-1)).toEqual(["confirm_pair", { pair: "p7", accept: true, own: false }]);
  // Used up: the next time there's a fresh start.
  expect(store.state.invite).toBeNull();
  await step(() => m.emit("sharere://event", { type: "pair_finished", pair_id: "p7", peer: "ff66", success: false, error: "no" }));
  await step(() => store.cancelPair());

  // The same device, now next to this one: words for the same room.
  await step(() => m.emit("sharere://event", { type: "pair_code", pair_id: "p9", peer: "ff66", peer_name: "Sam's PC", code: "555666", remote: false }));
  expect(dialog("Pair with Sam's PC")?.textContent).toContain("shows the same code");
  await step(() => store.cancelPair());

  // A window opened later shows the invite that still works.
  m.openInvite = { code: "sharere-invite-still", ms_left: 60_000 };
  await step(() => store.loadState());
  await step(() => store.openFar());
  expect(shown()).toBe("sharere-invite-still");
  expect(m.count("create_invite")).toBe(1);
});

test("pairing with someone far away: using an invite", async () => {
  const { m, store, rtl, step, dialog, button } = await boot("");
  await step(() => store.openFar());
  const box = () => document.getElementById("join-invite") as HTMLTextAreaElement;
  const join = async (text: string) => {
    await step(() => rtl.fireEvent.change(box(), { target: { value: text } }));
    await step(() => button(dialog("Pair with someone far away"), "Join")!.click(), 100);
  };
  await join("hello");
  expect(document.querySelector('[role="alert"]')?.textContent).toContain("isn't a Sharere invite");
  expect(m.count("join_invite")).toBe(0);

  await join("sharere-invite-xyz");
  expect(m.count("join_invite")).toBe(1);
  expect(dialog("Contacting the other person")).toBeTruthy();
  await step(() => m.emit("sharere://event", { type: "pair_code", pair_id: "p8", peer: "ee55", peer_name: "Ana's Mac", code: "333444" }));
  expect(dialog("Pair with Ana's Mac")?.textContent).toContain("333 444");

  // An invite that no longer works says so.
  await step(() => m.pairReply!.reject("this invite is no longer valid: ask for a new one"));
  expect(dialog("Pair with Ana's Mac")?.textContent).toContain("no longer valid");
});

test("a send looking for a direct connection says so", async () => {
  const { m, step, row } = await boot("");
  const t = { id: "d1", direction: "send", peer: "aa11", peer_name: "Work PC", files: 1, folders: 0, total_bytes: 5e6, names: ["v.mp4"], has_text: false };
  const sub = () => row("d1")!.querySelector('[data-part="sub"]')!.textContent;
  await step(() => m.emit("sharere://event", { type: "started", transfer: t }));
  expect(sub()).toBe("Waiting for the other device…");
  await step(() => m.emit("sharere://event", { type: "path", id: "d1", path: "relay" }));
  expect(sub()).toBe("Looking for a direct connection…");
  await step(() => m.emit("sharere://event", { type: "reconnecting", id: "d1" }));
  expect(sub()).toContain("reconnecting");
  await step(() => m.emit("sharere://event", { type: "path", id: "d1", path: "direct" }));
  expect(sub()).not.toContain("reconnecting");
});
