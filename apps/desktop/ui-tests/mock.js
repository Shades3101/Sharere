
// Fake backend: records commands, lets checks.js control replies and events.
(function () {
  // Headless Chrome here has no display, so animation frames never come.
  window.requestAnimationFrame = (cb) => setTimeout(() => cb(performance.now()), 16);
  const handlers = {};
  window.calls = [];
  window.pendingSends = [];       // [{args, resolve, reject}]
  window.pairReply = null;        // {resolve, reject} of the current "pair"
  window.failStartup = location.hash === "#fatal";
  const devices = [
    { id: "aa11", name: "Work PC", os: "windows", paired: true, online: true, addrs: [], version: "0.1.0" },
    { id: "cc33", name: "Other Mac", os: "macos", paired: false, online: true, addrs: [], version: "0.1.0" },
    { id: "dd44", name: "Old Laptop", os: "linux", paired: true, online: true, addrs: [], version: "0.0.9", compatible: false },
  ];
  const info = { id: "ff", version: "0.1.0", os: "macos", autostart: false,
    settings: { device_name: "Me", download_dir: "/x", ask_before_receiving: false, visible: true,
      name_confirmed: location.hash !== "#welcome" } };
  window.emit = (name, payload) => (handlers[name] || []).forEach((h) => h({ payload }));
  const invoke = (cmd, args) => {
    window.calls.push([cmd, args]);
    switch (cmd) {
      case "startup_status": return window.failStartup ? Promise.reject("data folder in use") : Promise.resolve(true);
      case "retry_start": window.failStartup = false; return Promise.resolve(null);
      case "app_info": return Promise.resolve(info);
      case "diagnostics": return Promise.resolve("Sharere 0.1.0 on macos\n--- recent log ---\nline");
      case "copy_text": window.copied = args.text; return Promise.resolve(null);
      case "journal": return Promise.resolve(location.hash === "#reopen" ? [
        { channel: "event", payload: { type: "started", transfer: { id: "r1", direction: "receive", peer: "aa11", peer_name: "Work PC", files: 1, folders: 0, total_bytes: 10, names: ["photo.jpg"], has_text: false } } },
        { channel: "event", payload: { type: "completed", id: "r1", saved_to: ["/x/photo.jpg"] } },
        { channel: "send", payload: { id: "s1", device: "aa11", paths: ["/x/report.pdf"] } },
        { channel: "event", payload: { type: "started", transfer: { id: "s1", direction: "send", peer: "aa11", peer_name: "Work PC", files: 1, folders: 0, total_bytes: 100, names: ["report.pdf"], has_text: false } } },
        { channel: "event", payload: { type: "progress", id: "s1", done: 40, total: 100 } },
        { channel: "event", payload: { type: "failed", id: "s1", error: "connection lost" } },
        { channel: "text", payload: { id: "t9", from: "Work PC", text: "old text", copied: true } },
        { channel: "event", payload: { type: "pair_code", pair_id: "p9", peer: "cc33", peer_name: "Other Mac", code: "654321" } },
      ] : []);
      case "take_pending_sends": return Promise.resolve([]);
      case "check_update": return Promise.resolve(window.offerUpdate ? { version: "9.9.9", notes: "Newer" } : null);
      case "install_update": return new Promise(() => {}); // the real one restarts the app
      case "save_settings": info.settings = { ...args.settings, name_confirmed: true }; return Promise.resolve(null);
      case "list_devices": return Promise.resolve(devices);
      case "pending_offers": case "take_pending_paths": return Promise.resolve([]);
      case "clipboard_contents": return window.clip ? Promise.resolve(window.clip) : Promise.reject("The clipboard is empty. Copy files, an image or some text first.");
      case "send_clipboard": return new Promise(() => {});
      case "send_paths": return new Promise((resolve, reject) => window.pendingSends.push({ args, resolve, reject }));
      case "pair": return new Promise((resolve, reject) => { window.pairReply = { resolve, reject }; });
      default: return Promise.resolve(true);
    }
  };
  window.__TAURI__ = {
    core: { invoke },
    event: { listen: async (name, cb) => { (handlers[name] = handlers[name] || []).push(cb); return () => {}; } },
    webview: { getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) },
  };
})();
