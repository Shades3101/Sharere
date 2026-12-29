// Fake backend: records commands, lets tests control replies and events.
// The same data as the old headless-Chrome mock (ui-tests/mock.js).

export type Scenario = "" | "fatal" | "welcome" | "reopen";

export function installMock(scenario: Scenario) {
  const handlers: Record<string, ((e: { payload: any }) => void)[]> = {};
  const m = {
    info: null as any,
    calls: [] as [string, any][],
    pendingSends: [] as { args: any; resolve: (v: unknown) => void; reject: (e: unknown) => void }[],
    pairReply: null as null | { resolve: (v: unknown) => void; reject: (e: unknown) => void },
    failStartup: scenario === "fatal",
    offerUpdate: false,
    openInvite: null as null | { code: string; ms_left: number },
    pendingPaths: [] as string[], // what "Send with Sharere" handed over
    clip: null as any,
    copied: undefined as string | undefined,
    removeFails: null as string | null,
    emit: (name: string, payload: any) => (handlers[name] || []).forEach((h) => h({ payload })),
    count: (cmd: string) => m.calls.filter(([c]) => c === cmd).length,
  };
  const devices = [
    { id: "aa11", name: "Work PC", os: "windows", paired: true, online: true, addrs: [], version: "0.1.0" },
    { id: "cc33", name: "Other Mac", os: "macos", paired: false, online: true, addrs: [], version: "0.1.0" },
    { id: "dd44", name: "Old Laptop", os: "linux", paired: true, online: true, addrs: [], version: "0.0.9", compatible: false },
  ];
  const info = {
    id: "ff", version: "0.1.0", os: "macos", autostart: false, package: false,
    settings: { device_name: "Me", download_dir: "/x", ask_before_receiving: false, visible: true,
      name_confirmed: scenario !== "welcome" },
  };
  m.info = info;
  const journal = scenario === "reopen" ? [
    { channel: "event", payload: { type: "started", transfer: { id: "r1", direction: "receive", peer: "aa11", peer_name: "Work PC", files: 1, folders: 0, total_bytes: 10, names: ["photo.jpg"], has_text: false } } },
    { channel: "event", payload: { type: "completed", id: "r1", saved_to: ["/x/photo.jpg"] } },
    { channel: "send", payload: { id: "s1", device: "aa11", paths: ["/x/report.pdf"] } },
    { channel: "event", payload: { type: "started", transfer: { id: "s1", direction: "send", peer: "aa11", peer_name: "Work PC", files: 1, folders: 0, total_bytes: 100, names: ["report.pdf"], has_text: false } } },
    { channel: "event", payload: { type: "progress", id: "s1", done: 40, total: 100 } },
    { channel: "event", payload: { type: "failed", id: "s1", error: "connection lost" } },
    { channel: "text", payload: { id: "t9", from: "Work PC", text: "old text", copied: true } },
    { channel: "event", payload: { type: "pair_code", pair_id: "p9", peer: "cc33", peer_name: "Other Mac", code: "654321" } },
  ] : [];

  const invoke = (cmd: string, args?: any): Promise<any> => {
    m.calls.push([cmd, args]);
    switch (cmd) {
      case "startup_status": return m.failStartup ? Promise.reject("data folder in use") : Promise.resolve(true);
      case "retry_start": m.failStartup = false; return Promise.resolve(null);
      case "app_info": return Promise.resolve(structuredClone(info));
      case "diagnostics": return Promise.resolve("Sharere 0.1.0 on macos\n--- recent log ---\nline");
      case "copy_text": m.copied = args.text; return Promise.resolve(null);
      case "remove_app": return m.removeFails ? Promise.reject(m.removeFails) : new Promise(() => {}); // the real one quits
      case "journal": return Promise.resolve(journal);
      case "take_pending_sends": return Promise.resolve([]);
      case "check_update": return Promise.resolve(m.offerUpdate ? { version: "9.9.9", notes: "Newer" } : null);
      case "install_update": return new Promise(() => {}); // the real one restarts the app
      case "save_settings": info.settings = { ...args.settings, name_confirmed: true }; return Promise.resolve(null);
      case "list_devices": return Promise.resolve(structuredClone(devices));
      case "pending_offers": return Promise.resolve([]);
      case "take_pending_paths": return Promise.resolve(m.pendingPaths.splice(0));
      case "clipboard_contents": return m.clip ? Promise.resolve(m.clip) : Promise.reject("The clipboard is empty. Copy files, an image or some text first.");
      case "send_clipboard": return new Promise(() => {});
      case "send_paths": return new Promise((resolve, reject) => m.pendingSends.push({ args, resolve, reject }));
      case "open_invite": return Promise.resolve(m.openInvite);
      case "create_invite": return Promise.resolve("sharere-invite-abc234");
      case "invite_device": return args.invite.includes("sharere-invite-") ? Promise.resolve("ee55")
        : Promise.reject("that isn't a Sharere invite: copy the whole code you were sent");
      case "join_invite": return new Promise((resolve, reject) => { m.pairReply = { resolve, reject }; });
      case "pair": return new Promise((resolve, reject) => { m.pairReply = { resolve, reject }; });
      default: return Promise.resolve(true);
    }
  };
  window.__TAURI__ = {
    core: { invoke },
    event: { listen: async (name: string, cb: any) => { (handlers[name] ||= []).push(cb); return () => {}; } },
    webview: { getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) },
  } as any;
  return m;
}
