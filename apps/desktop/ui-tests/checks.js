// Window checks run by run.sh. Each "check" prints PASS or FAIL.

// Scripted checks for the second-review UI fixes. Results go into <pre id=results>.
const out = [];
const check = (name, ok, detail = "") => out.push(`${ok ? "PASS" : "FAIL"} ${name}${detail ? " — " + detail : ""}`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const rowOf = (id) => state.rows.get(id);
const count = (cmd) => calls.filter(([c]) => c === cmd).length;

async function run() {
  await sleep(400);
  if (location.hash === "#fatal") {
    const b = document.getElementById("fatal");
    const buttons = [...b.querySelectorAll("button")].map((x) => x.textContent);
    check("startup failure offers Try again and Quit", !b.hidden && buttons.includes("Try again") && buttons.includes("Quit Sharere"), buttons.join(","));
    const again = b.querySelector("button");
    again.click();
    again.click(); // double-click
    await sleep(300);
    check("Try again restarts once and hides the banner", count("retry_start") === 1 && b.hidden, `retry_start x${count("retry_start")}`);
    return report();
  }

  if (location.hash === "#reopen") {
    // A window opened again rebuilds what happened while it was closed.
    const r1 = state.transfers.get("r1"), s1 = state.transfers.get("s1");
    check("finished transfer is listed", r1 && r1.status === "done", r1 && r1.status);
    check("failed send keeps its progress and error", s1 && s1.status === "failed" && s1.done === 40 && s1.message === "connection lost");
    const retry = [...rowOf("s1").actions.querySelectorAll("button")].find((b) => b.textContent === "Try again");
    check("failed send can be tried again", !!retry);
    retry.click();
    await sleep(50);
    const again = pendingSends.at(-1);
    check("Try again resends the same files", again && again.args.paths[0] === "/x/report.pdf" && again.args.transfer === "s1", JSON.stringify(again && again.args));
    check("open pairing request is shown", document.getElementById("pair-dialog").open && document.getElementById("pair-dialog").textContent.includes("654 321"));
    check("old texts don't pop up again", !document.querySelector(".toast") || !document.querySelector(".toast").textContent.includes("old text"));
    await loadState();
    check("replayed only once", [...state.transfers.keys()].filter((k) => k === "r1").length === 1 && count("journal") === 1);
    return report();
  }
  if (location.hash === "#welcome") {
    const dlg = document.getElementById("name-dialog");
    check("first launch asks for a name", dlg.open && document.getElementById("name-input").value === "Me");
    document.getElementById("name-input").value = "  Kitchen laptop ";
    document.getElementById("name-form").requestSubmit();
    await sleep(200);
    const saved = calls.filter(([c]) => c === "save_settings").map(([, a]) => a.settings.device_name);
    check("the chosen name is saved", saved.length === 1 && saved[0] === "Kitchen laptop" && !dlg.open, JSON.stringify(saved));
    await loadState();
    check("it isn't asked again", !dlg.open && count("save_settings") === 1);
    return report();
  }
  check("no name question once confirmed", !document.getElementById("name-dialog").open);

  // 1. A late failure from an older attempt doesn't mark the retry failed.
  startSend("aa11", ["/x/big.bin"]);
  const id = pendingSends[0].args.transfer;
  onRestarted();                                    // network side restarted
  check("row shows interrupted", state.transfers.get(id).status === "failed");
  startSend("aa11", ["/x/big.bin"], id);           // user clicks Try again
  pendingSends[0].reject("couldn't reach the device");  // the OLD attempt fails late
  await sleep(50);
  check("stale failure ignored", state.transfers.get(id).status === "active", state.transfers.get(id).status);
  pendingSends[1].reject("real failure");
  await sleep(50);
  check("current attempt's failure still shown", state.transfers.get(id).status === "failed");

  // 2. Double-click on Try again doesn't cancel the retry.
  await sleep(50);
  let btn = rowOf(id).actions.querySelector("button");
  check("Try again button shown", btn && btn.textContent === "Try again", btn && btn.textContent);
  btn.click();
  await sleep(120);                                // next animation frame: button swapped to Cancel
  btn = rowOf(id).actions.querySelector("button");
  const cancelsBefore = count("cancel");
  btn && btn.click();                              // second half of the double-click
  check("button became Cancel", btn && btn.textContent === "Cancel", btn && btn.textContent);
  check("double-click doesn't cancel", count("cancel") === cancelsBefore);
  await sleep(700);
  rowOf(id).actions.querySelector("button").click();
  check("a later click does cancel", count("cancel") === cancelsBefore + 1);

  // 3. A pairing cancelled while connecting, that fails before a code,
  //    doesn't auto-decline the next request from that device.
  startPairing(state.devices.find((d) => d.id === "cc33"));
  await sleep(50);
  document.getElementById("pair-no").click();      // Cancel while "Contacting…"
  pairReply.reject("the other device didn't answer");
  await sleep(50);
  const declinesBefore = calls.filter(([c, a]) => c === "confirm_pair" && a && a.accept === false).length;
  emit("sharere://event", { type: "pair_code", pair_id: "p2", peer: "cc33", peer_name: "Other Mac", code: "123456" });
  await sleep(50);
  const declinesAfter = calls.filter(([c, a]) => c === "confirm_pair" && a && a.accept === false).length;
  check("next pairing request is shown, not auto-declined", declinesAfter === declinesBefore && document.getElementById("pair-dialog").open);
  document.getElementById("pair-dialog").close(); state.pair = null;

  // 4. Received text that couldn't be copied is labelled correctly, and a
  //    second one doesn't replace the first.
  const tt = (tid) => ({ id: tid, direction: "receive", peer: "aa11", peer_name: "Work PC", files: 0, folders: 0, total_bytes: 0, names: [], has_text: true });
  emit("sharere://event", { type: "started", transfer: tt("t1") });
  emit("sharere://text", { id: "t1", from: "Work PC", text: "first text", copied: false });
  emit("sharere://event", { type: "completed", id: "t1", saved_to: [] });
  emit("sharere://event", { type: "started", transfer: tt("t2") });
  emit("sharere://text", { id: "t2", from: "Work PC", text: "second text", copied: false });
  emit("sharere://event", { type: "completed", id: "t2", saved_to: [] });
  await sleep(120);
  const sub = rowOf("t1").sub.textContent;
  check("uncopied text says Received", sub === "Received", sub);
  const body = document.getElementById("text-body").value;
  check("both texts kept", body.includes("first text") && body.includes("second text"), JSON.stringify(body));

  // 5. A paired device whose Sharere can't receive from this version says
  //    so, and sending to it is refused before anything starts.
  const old = document.querySelector('.tile[data-id="dd44"]');
  check("incompatible device says Needs update", !!old && old.textContent.includes("Needs update"), old && old.textContent);
  const sendsBefore = pendingSends.length;
  check("sending to it is refused", startSend("dd44", ["/x/a.txt"]) === false && pendingSends.length === sendsBefore);

  // 6. A slow transfer says why, for each side, and stops saying it once
  //    it's fast again or finished.
  const st = { id: "s9", direction: "send", peer: "aa11", peer_name: "Acer", files: 1, folders: 0, total_bytes: 7e9, names: ["big.mkv"], has_text: false };
  emit("sharere://event", { type: "started", transfer: st });
  emit("sharere://event", { type: "progress", id: "s9", done: 1e8, total: 7e9 });
  emit("sharere://event", { type: "slow", id: "s9", here: null, there: { other_traffic: { kb_per_s: 1300 } } });
  await sleep(120);
  let why = rowOf("s9").why;
  check("slow transfer names the other device's reason", !why.hidden && why.textContent.startsWith("Other apps on Acer are using the network (1.3 MB/s)."), why.textContent);
  emit("sharere://event", { type: "slow", id: "s9", here: { congested: { delay_ms: 650 } }, there: { weak_wifi: { link_mbps: 54 } } });
  await sleep(120);
  check("both sides' reasons are shown", why.textContent.includes("Acer's Wi-Fi link is slow (54 Mbit/s)") && why.textContent.includes("650 ms"), why.textContent);
  emit("sharere://event", { type: "slow", id: "s9", here: null, there: null });
  await sleep(120);
  check("the reason goes away when it's fast again", why.hidden && why.textContent === "", why.textContent);
  emit("sharere://event", { type: "slow", id: "s9", here: { weak_wifi: { link_mbps: 30 } }, there: null });
  emit("sharere://event", { type: "completed", id: "s9", saved_to: [] });
  await sleep(120);
  check("a finished transfer shows no reason", why.hidden, why.textContent);

  // 7. An available update shows a bar; installing it is asked for once.
  window.offerUpdate = true;
  await checkUpdate();
  const bar = document.getElementById("update-bar");
  check("update bar shown", !bar.hidden && bar.textContent.includes("9.9.9"), bar.textContent);
  const install = bar.querySelector("button.primary");
  install.click(); install.click();
  await sleep(50);
  // A transfer from the checks above is still running, so it asks first.
  const confirmDlg = document.getElementById("confirm-dialog");
  check("asks before stopping transfers", confirmDlg.open && count("install_update") === 0);
  document.getElementById("confirm-yes").click();
  await sleep(50);
  check("install requested once", count("install_update") === 1 && install.disabled, `x${count("install_update")}`);

  // 6. Copy diagnostics puts the report on the clipboard.
  document.getElementById("set-diag").click();
  await sleep(100);
  check("diagnostics copied", typeof window.copied === "string" && window.copied.includes("recent log"), String(window.copied));
  // Cmd/Ctrl+V sends what was copied.
  for (const d of document.querySelectorAll("dialog[open]")) d.close();
  const paste = (target = document.body) =>
    target.dispatchEvent(new KeyboardEvent("keydown", { key: "v", metaKey: true, bubbles: true }));
  window.clip = { kind: "image", paths: ["/data/clipboard/Clipboard image x.png"] };
  let sends = pendingSends.length;
  paste();
  await sleep(150);
  const img = pendingSends.at(-1);
  check("⌘V sends a copied image to the only device that can receive",
    pendingSends.length === sends + 1 && img.args.id === "aa11" && img.args.paths[0].endsWith(".png"), JSON.stringify(img && img.args));
  window.clip = { kind: "text" };
  paste();
  await sleep(150);
  check("⌘V sends copied text as a message", count("send_clipboard") === 1, `send_clipboard x${count("send_clipboard")}`);
  sends = pendingSends.length;
  const field = document.querySelector("input");
  const askedBefore = count("clipboard_contents");
  paste(field);
  await sleep(150);
  check("⌘V in a text field pastes text, doesn't send", count("clipboard_contents") === askedBefore && pendingSends.length === sends);
  window.clip = null;
  paste();
  await sleep(150);
  const t = [...document.querySelectorAll(".toast")].at(-1);
  check("an empty clipboard says what to copy", t && t.textContent.includes("Copy files, an image or some text"), t && t.textContent);
  report();
}
function report() {
  const pre = document.createElement("pre");
  pre.id = "results";
  pre.textContent = out.join("\n");
  document.body.append(pre);
}
window.addEventListener("load", () => run().catch((e) => { out.push("ERROR " + e.stack); report(); }));
