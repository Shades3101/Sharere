# Sharere Phase 1: bug check report (M5)

Date: 5 December 2026. Covers Phase 1 (same network only). The fixes are in
commits from `f17c5ec` on; the last one is the round-4 fix.

## Summary

| Check | Result |
|---|---|
| Review round 1: 6 areas, each finding challenged by 3 independent checkers | **64 bugs confirmed** (1 critical, 3 high, 35 medium, 25 low). 63 fixed, 1 kept as a known limitation. 20 more findings were reported but never challenged (round cap); each was checked by hand: 19 were already fixed, 1 was fixed afterwards. |
| Review round 2: the fixes themselves, looking for regressions | **26 more problems found and fixed** (12 upheld by both checkers, 14 judged by hand after the checkers hit a usage limit), plus 1 found in self-review. 2 findings rejected. See [Review round 2](#review-round-2). |
| Review round 3: the round-2 fixes | **9 more problems confirmed by both checkers** (all low severity) **and fixed**, plus 1 test-timing margin. Nothing rejected. See [Review round 3](#review-round-3). |
| Review round 4: the round-3 fixes | **1 more problem confirmed by both checkers** (low severity, CLI only: a side effect of a round-3 fix) **and fixed**, with two new terminal tests. See [Review round 4](#review-round-4). |
| Review rounds 5 and 6 | **Nothing found.** Round 5 (2 reviewers) read the round-4 fix; round 6 (3 fresh reviewers) re-read all round-3 and round-4 fixes. **Two clean rounds in a row: the plan's stopping rule is met.** |
| Bugs found by running the app and stress tests | 13 found and fixed (list below). |
| Dependency scan (`cargo audit`, 711 crates) | **No known vulnerabilities.** Warnings only (details below). |
| Fuzzing, at least one hour per run | No crash or hang in Sharere. Two runs failed, both because a **test** expected Sharere to accept names it deliberately refuses. The tests were corrected. **The final hour, on the round-2 code (`91ec4c7`): 43 full passes, 0 failures.** |
| Property test: random folder trees sent and compared byte for byte | Passes (300 trees per run, repeated for an hour). |
| Stress tests on one Mac | All passed (table below). |
| Compiles on Windows and Linux | `clippy -D warnings` is clean for the core, the CLI, the tests and the desktop app on both. This was a cross-check from macOS (see "What could not be tested"). |
| Automated tests | **77 Rust tests**, all passing: 32 unit, 6 fuzz/property, 37 end-to-end, 2 in a real terminal (Linux and macOS). Plus **12 window checks** (headless Chrome against a fake backend, `apps/desktop/ui-tests/run.sh`), all passing. |

## How the review worked

Six reviewer agents each read one area of the code:

- the transfer protocol;
- file handling;
- concurrency;
- pairing and security;
- differences between Windows, macOS and Linux;
- the desktop app.

Every bug a reviewer reported went to three independent checker agents, each told to try to prove it was not real. Only bugs the checkers could not refute count as confirmed. In total about 225 agents took part.

A second review then looked only at the fixes, searching for new bugs they introduced and for fixes that don't fully work. Each finding had to survive two skeptics.

## Bugs found by the review, and their fixes

"Test" names an automated test that fails if the bug comes back. Where there is none, the column says how the fix was checked. The plan asked for a regression test for every fix. That was not possible for 30 of them:

- **Desktop window behaviour:** window checks were only added in round 2, and cover the round-2 fixes plus #13/#23.
- **Discovery on a real network:** needs multicast between two machines.
- **Windows- or Linux-only behaviour:** can only be checked on those systems.

Each of these is marked "no automated test".

| # | Sev. | Bug | Fix | Test / how checked |
|---|---|---|---|---|
| 1 | critical | The desktop app didn't compile on Windows or Linux (a macOS-only autostart call). | Call it on macOS only. | Cross-platform `clippy -D warnings`, Windows and Linux. |
| 2 | high | Drag-and-drop picked the wrong device tile on Retina Macs and Linux (pixel scaling). | Scale coordinates only on Windows. | No automated test (UI). Checked on macOS. |
| 3 | high | An unpaired device could make the app buffer about 3 GB per connection (QUIC flow control unbounded). | 64 MiB per connection, 16 MiB per stream (4 MiB since 0.8.2), few streams. | Code review; `hostile_peer_cannot_break_receiver`. |
| 4 | high | macOS builds were unsigned ("Sharere is damaged" on Apple Silicon). | Ad-hoc signing of the whole bundle. | `codesign --verify` on the built app. |
| 5, 11 | medium | A retried offer while the prompt was open made both attempts be declined. | Each prompt has a token; the newer attempt takes over. | `retried_offer_takes_over_the_open_prompt` |
| 6, 10 | medium | Cancel was ignored while connecting or between retries. | Cancel flag registered before connecting; checked everywhere. | `cancel_while_connecting_stops_the_send` |
| 7 | medium | In "Ask" mode every automatic retry asked again and was declined after 2 minutes. | Accepted transfers are remembered. | `retry_of_accepted_transfer_does_not_ask_again` |
| 8 | medium | Partial data of cancelled transfers stayed on disk forever. | Removed on cancel; stale partial folders swept hourly. | `receiver_cancel_is_reported_to_sender`, `stale_cleanup_only_touches_our_folders` |
| 9, 41 | medium | Very large selections failed only after all data was sent. | Checksums sent per file; too-large offers refused up front. | `oversized_offers_are_refused_before_sending` |
| 12, 43 | medium | The receiver's prompt stayed open after the sender cancelled. | Prompt withdrawn when the sender leaves. | `sender_cancel_withdraws_the_prompt` |
| 13, 23 | medium | Saving settings restarted the network side and left transfers stuck as "active". | Settings apply live; on a restart, running rows show "Interrupted". | Window check "row shows interrupted". |
| 14 | medium | An unpaired device could exhaust memory through the open "hello" exchange. | 512-byte limit, 5 s deadline, reads in chunks. | `hello_is_small_and_time_limited` |
| 15 | medium | Pairing could end paired on one side only. | One shared deadline; prompt always dismissed. | `pairing_needs_both_confirmations` |
| 16 | medium | One idle connection could block pairing for good. | Busy lock taken only after the request arrives, with time limits. | `idle_pairing_connection_does_not_block_pairing` |
| 17 | medium | A pairing prompt stayed open after the other device left. | Prompt closes when the connection ends. | `pairing_prompt_closes_when_the_other_side_leaves` |
| 18 | medium | Fake network announcements could overwrite a paired device's addresses. | Addresses saved only after an authenticated hello. | Code review; no automated test (needs mDNS). |
| 19 | medium | Fake announcements could make the app dial without limit. | Caps on pending, concurrent and tracked unknown devices. | Code review; no automated test (needs mDNS). |
| 20 | medium | CLI `listen --ask`: a new prompt replaced the open one, so "y" could confirm the wrong thing. | Prompts are queued; stale input ignored. | Manual CLI run. |
| 21 | medium | One file name invalid on another OS made a whole folder unsendable. | That item is skipped and reported. | `collect_skips_what_it_cannot_send`, `device_names_are_left_out_and_reported` |
| 22 | medium | macOS: clicking the Dock icon didn't reopen the closed window. | Handles the Dock "reopen" event. | No automated test (UI). |
| 24 | medium | "Try again" could resend the wrong files when several sends went to one device. | Each send tracked by its own transfer id. | No automated test (UI). |
| 25 | medium | Launching with files when the app wasn't running said "no devices online". | Waits briefly for discovery; files handed over once ready. | Manual run. |
| 26 | medium | One unreadable file aborted a whole transfer. | Unreadable at selection time: skipped and reported. | `collect_skips_what_it_cannot_send`. A file that becomes unreadable *during* a send still stops it (limitation). |
| 27 | medium | Links and special files were dropped silently. | Skipped items are listed to the user. | `collect_skips_what_it_cannot_send` |
| 28 | medium | A device whose first hello failed never appeared. | Unanswered devices are retried. | Code review; no automated test (needs mDNS). |
| 29 | medium | Saved addresses broke after every restart (random port). | Each device keeps a fixed port. | `port_is_remembered`, `pairing_survives_restart` |
| 30, 33 | medium | "Hidden" mode still contacted every device and revealed its name. | Hidden devices contact only paired devices and refuse pairing. | `hidden_device_refuses_pairing` |
| 31 | medium | The CLI and the app could run on one data folder at once and undo each other. | Lock file: one Sharere per data folder. | `second_node_on_same_data_dir_is_refused` |
| 32 | medium | A crafted date could crash finalizing on Windows. | Dates outside year 1970–9999 are ignored. | `hand_made_transfers_absurd_date_and_bad_checksum` |
| 34, 50 | medium | A renamed device kept its old name on other devices. | Names of known devices refresh about once a minute. | Code review. |
| 35 | medium | Two picked items with the same name failed the send. | The second is numbered, e.g. "notes (1)". | `collect_numbers_duplicate_top_level_names` |
| 36 | medium | A folder with one unreadable subfolder (e.g. a whole drive) couldn't be sent. | That subfolder is skipped and reported. | `collect_skips_what_it_cannot_send` |
| 37 | medium | A pairing code could be guessed by repeated silent attempts. | Nonce commitment, delay and growing back-off. | Code review; `code_is_six_digits_and_order_sensitive` |
| 38 | medium | Transfer rows were rebuilt 10×/s, so button clicks got lost. | Rows update in place. | No automated test (UI). |
| 39 | medium | Startup errors were never shown ("Starting…" forever). | The window asks for the startup status. | No automated test (UI). |
| 40 | low | Receiver-side failures weren't reported; the sender retried blindly. | The receiver sends its reason; the sender stops. | `receiver_problem_is_reported_to_sender` |
| 42 | low | If the final "OK" was lost, the retry saved a duplicate copy. | The receiver answers "already done". | `retry_of_finished_transfer_is_not_duplicated` |
| 44 | low | Finalizing could overwrite or half-save files. | Never overwrites; existing names get numbered. | `existing_names_get_numbered`. Not atomic across many files (limitation). |
| 45 | low | Two receives at once could fill the disk. | Disk space reserved across concurrent receives. | Code review. |
| 46 | low | Cancel just before finalizing still saved the files. | Cancel checked right before finalizing. | Code review. |
| 47 | low | Resume was all-or-nothing when the selection changed. | Unchanged files keep their progress. | `resume_keeps_unchanged_files_when_selection_changes` |
| 48 | low | A crash could wipe the paired-device list. | Atomic write with fsync; a corrupt file is set aside. | `persists_and_reloads`, `corrupt_file_is_set_aside` |
| 49 | low | Windows: picking a RAM disk or virtual drive failed. | Absolute path instead of `canonicalize`. | `picked_dot_and_roots_get_a_name` |
| 51 | low | Invisible or text-direction characters could disguise `.exe` as `.pdf`. | Rejected in file and device names. | `rejects_disguised_names` |
| 52 | low | Forgetting a device didn't stop its running transfers. | Its transfers and prompts are stopped. | `forgetting_stops_a_running_transfer` |
| 53 | low | CLI: peer text could inject terminal escape codes. | Control characters removed. | `peer_text_is_cleaned` |
| 54 | low | macOS: purgeable space not counted as free. | **Not fixed** (limitation). | — |
| 55 | low | Windows: the `.partial` folder was visible. | Marked hidden. | Compile-checked only (Windows). |
| 56 | low | Linux without a tray: no way to quit. | Quit button in Settings. | No automated test (UI). |
| 57 | low | "Try again" lost the resumable transfer if the device was offline. | The row stays; "Try again" resumes. | No automated test (UI). |
| 58 | low | Received text was lost when copying to the clipboard failed. | The text is shown in a dialog. | No automated test (UI). |
| 59 | low | Files weren't forced to disk before "Sent". | fsync before success (see limitations for many small files). | Stress tests. |
| 60 | low | An empty-folder send was shown as "a message". | Folders counted separately. | `empty_folders_are_reported_as_folders` |
| 61 | low | Offers that arrived before the window was ready were lost. | The window fetches pending offers on load. | No automated test (UI). |
| 62 | low | CLI: lines typed early answered the next prompt. | Input read only while a prompt is shown. | Manual CLI run. |
| 63 | low | macOS: "open at login" recorded a temporary path when run from the DMG. | Refused there, with a hint to move the app to Applications. | Code review. |
| 64 | low | Esc on the incoming dialog could auto-decline queued offers unseen. | Esc declines only the offer shown; the next one appears. | No automated test (UI). |

### The 20 findings that were not challenged

The first review reported 20 more findings than its checkers had capacity for. Each was compared with the code by hand:

- **Already fixed, as duplicates of rows above:**
  - names that clash on the receiver's file system (NFC/NFD, case);
  - files changed while being sent;
  - "Try again" duplicates;
  - Ask-mode retries;
  - receiver-side refusals shown as "declined";
  - the pairing "Cancel" button;
  - the wrong message when the other side cancels pairing;
  - stale-partial cleanup touching user folders;
  - forgotten devices staying listed;
  - Windows Roaming AppData;
  - CLI prompt mix-ups.
- **Already fixed, separately:**
  - the progress task leaking;
  - a "failed" notification for a superseded attempt;
  - unescaped device names in Linux notifications;
  - relative paths from a second launch;
  - names growing past 255 bytes when numbered.
- **Fixed afterwards (`dde1a42`):** a paired device could make the receiver decode millions of tiny entries (hundreds of MB) before the count was checked. Lists are now refused as soon as their length is read. Test: `oversized_lists_are_refused_while_decoding`.

## Bugs found by running and stress-testing

1. Two copies on one Mac couldn't reach each other over the Mac's own Wi-Fi address. They now use loopback with each other.
2. Connecting to an offline device hung, and quitting took minutes. Connecting now has a 10 s limit and shutdown a 3 s limit. Test: `offline_device_fails_fast`.
3. The data-folder lock wasn't released on shutdown. Test: `pairing_survives_restart`.
4. Sending right after launch failed. It now waits briefly for discovery.
5. Dead devices were noticed slowly. Now about 15 s (idle timeout plus keep-alive).
6. The CLI binary `sharere` was overwritten by the app binary `Sharere` on case-insensitive disks. The CLI is now `sharere-cli`.
7. The CLI's input queue could be flooded, and it spun on a closed input.
8. A file sent alone was saved as `big.bin/` (an empty path join).
9. Forcing every file to disk made 100,000 small files take over 10 minutes. With the new policy it takes 38.5 s.
10. Declining for lack of disk space left an empty work folder.
11. A sender stopped with Ctrl-C left the receiver's partial data behind. Ctrl-C now cancels properly.
12. The sender didn't stop when the receiver reported a problem.
13. The receiver waited forever if the sender said "done" without sending every file. It now gives up after 30 s.

## Fuzzing and property tests

The plan named `cargo-fuzz`, which needs nightly Rust. The same targets run on stable Rust as `proptest` tests in [crates/sharere-core/tests/fuzz.rs](../crates/sharere-core/tests/fuzz.rs):

- every message decoder gets random and mutated bytes;
- random paths are checked so that no accepted offer can leave the download folder;
- a hostile paired device sends 300 rounds of malformed transfers;
- random folder trees are sent and compared byte for byte.

For long runs the tests are looped with `SHARERE_FUZZ_CASES=1000000 SHARERE_TREE_CASES=300` for an hour.

- **An early run** failed: the tree generator made names differing only in case, which Sharere refuses because macOS and Windows can't store both. The generator was fixed.
- **A run on the fixed code** failed after 17 clean passes (21 minutes): the generator made a file named `prn`, a Windows device name that Sharere skips and reports. The test now checks exactly that rule, and a fixed test (`device_names_are_left_out_and_reported`) keeps the case.
- **The next run** was stopped early (no failures) because the decoders then changed (`dde1a42`).
- **Two more runs** on the round-1 code (`dde1a42`, 47 passes) and on the round-2 code (`91ec4c7`, 43 passes) each ran a full hour with **no failures**. Later commits only touched the send registration (`c9a4f9f`) and tests (`d3f719e`).

No run found a crash, hang or wrong data in Sharere itself.

## Stress tests (one Intel MacBook Pro, both ends on the same machine)

| Test | Result |
|---|---|
| 1 GB file | 7.9 s (about 128 MB/s over loopback), checksum matches |
| 20 GB file | Checksum matches. It took 722 s because the connection went over the Mac's own Wi-Fi address instead of loopback. That's a same-machine effect, not Sharere, and is fixed for same-machine pairs. |
| 100,003 small files | All identical, 38.5 s |
| Receiver killed at 2 GB of a 5 GB file | Resumed on its own, checksum matches |
| Sender killed (`kill -9`) | Receiver notices within 19 s and keeps the partial data for resume |
| Sender cancels (Ctrl-C) | Receiver removes the partial data |
| Two senders at once to one receiver | Both arrive (`note.txt`, `note (1).txt`) |
| 200 MB into a 60 MB disk | Declined up front with "not enough disk space"; nothing left behind |
| Folder with a link, a special file, an unreadable file and bad names | Those 5 items skipped and listed; the rest sent |

The plan also asked for a 50 GB file (the largest tested was 20 GB), and for sleep/wake and Wi-Fi-off tests during a transfer. Those still need doing, on two machines.

## Dependency scan

`cargo audit` (1,617 advisories, 711 crates): **no vulnerabilities**. Warnings:

- *Unsound* `heapless 0.7.17`, pulled in by `postcard`: the advisories are about heapless's own data structures (`Deque`, `IndexMap`, `SortedLinkedList`, a lock-free stack). Sharere and postcard's decoding don't use them.
- *Unmaintained*: `atomic-polyfill`, `chrono`, `zbus_names`, `zvariant`, `zvariant_derive`. They come in through iroh and the Linux tray. No fixed versions are available yet.

`cargo deny` (licence check) was not run: it isn't installed here.

## Known limitations (deliberate, documented in the README)

- **macOS free space:** purgeable APFS space isn't counted, so a transfer that would fit after macOS frees space can be declined.
- **Many small files:** in transfers of more than 64 files, small files (under 8 MiB) aren't forced to disk one by one. The OS writes them within seconds. Large files, and every file of a small transfer, are.
- **Finalizing isn't atomic:** if the disk fails halfway, some files are in place and some aren't. Nothing is overwritten.
- **Files that become unreadable mid-send:** a file that becomes unreadable *during* a send stops it ("Try again" resumes the rest).
- **"Already received" is remembered in memory only:** a retry after the receiver restarted can save a second copy.
- **Windows 8.3 short names** (`PROGRA~1`) aren't checked for clashes.
- **macOS builds are not notarized:** ad-hoc signed only, so macOS asks once ("Open Anyway").
- **App and CLI can't share a data folder:** they can't run at the same time on one data folder (by design).
- **Trust model:** a paired device is trusted (it's your own laptop). It can still stall its own transfers. Everything an unpaired device can reach is size- and time-limited.
- **Pairing under attack:** a stranger on the network who keeps opening pairing connections can still slow pairing down. Each request now waits its turn instead of being refused, and the slow-down against code guessing only resets after a completed pairing.
- **Protocol version:** the transfer protocol changed during the bug check without a new version name (`sharere/send/1`). No copies were installed yet, so nothing is affected. Any future incompatible change must use a new name.

## What could not be tested here

- **Speed between two real laptops.** All measurements are from one Mac talking to itself. The M0 gate (at least 60% of the link speed) still has to be checked with `sharere-cli bench "<other laptop>"` on two machines.
- **Running on Windows and Linux.** The code compiles cleanly with full lints for both. The Windows check used the GNU toolchain from macOS, while CI uses MSVC. Nothing has run on those systems yet. The GitHub Actions workflows build and test on all three once the repo is pushed. One unit test could not have passed on Windows (it created files Windows can't store); that was fixed in round 2.
- **The window checks** run against a fake backend in headless Chrome, not inside the real app, and have not run in CI yet.
- **Sleep/wake, Wi-Fi dropping, 50 GB files:** these need two machines.

## Review round 2

Six reviewers read the fix commits, looking for new bugs and for fixes that don't fully work. They reported 43 findings, which come down to 28 distinct problems. Each finding was meant to go to two skeptics, but the agents hit a usage limit partway through:

- **12 problems were upheld by both skeptics.**
- **14 more were never challenged.** I checked each against the code myself and found them real.
- **2 were rejected.** One was refuted by both skeptics; the other is not a bug yet (see below).

Everything else was fixed. "Check" names the automated test or window check that fails if the bug comes back. Where it says "verified by hand", the old behaviour was reproduced first.

### Upheld by both skeptics

| Bug | Fix | Check |
|---|---|---|
| A unit test created `Icon\r` and `trailing.`, which Windows can't store, so the Windows CI job could never pass. | Those files are created on macOS/Linux only; a disguised name covers all systems. | `collect_skips_what_it_cannot_send` |
| Disk space already written was counted twice (gone from free space *and* still reserved), so a second transfer was declined for lack of space that was really there. | Reservations shrink as data arrives. | `reservation_shrinks_as_data_arrives` |
| Turning visibility off/on restarted the network side, but the old node still held the fixed port, so a random port was used and saved addresses went stale. | Event forwarders are stopped first; binding the port is retried for 3 s. | `restart_keeps_the_port_while_the_old_node_lets_go` |
| Two machines sharing a Docker or VM network address were taken for one machine; the other laptop's real address was replaced with `127.0.0.1`. | Only a device whose addresses are *all* ours counts as this machine. | `loopback_added_only_for_own_ips` |
| CLI `listen` and `pair` didn't exit in a terminal until Enter was pressed (stdin read on tokio's blocking pool). | stdin is read on a plain thread. | Verified by hand in a pseudo-terminal: the old build was still running 6 s after Ctrl-C, the new one exits at once. |
| A stranger that sent the first pairing message and went silent held the pairing slot; every other request was refused at once. | Requests wait their turn; the reveal wait is 5 s; the slow-down resets only after a completed pairing. | `silent_stranger_does_not_lock_out_pairing` |
| Sending a folder with a file name that isn't valid Unicode crashed the desktop send command; the row stayed stuck. | The skipped list is sent as lossy text. | Code review. |
| A retry arriving while the first attempt was finalizing received everything again and saved a duplicate. | "Already done" is checked again after waiting for the transfer lock. | Code review (needs exact timing). |
| Numbering a received name could loop forever (very long "extension", or a folder whose names can't be checked) while holding the save lock. | Long extensions are treated as part of the name; repeated errors end the search. | `numbering_always_ends` |
| The hourly stale-data sweep judged age by the folder's date, so it could delete a transfer that was being resumed. | Running transfers are skipped; age is the newest file inside; a resumed folder is touched. | `stale_cleanup_spares_folders_in_use` |
| Cancel was ignored while a large folder was being scanned or while waiting to find the device; the send then went ahead. | The transfer is registered before scanning. | `cancel_while_scanning_stops_the_send` |
| CLI `send`: Ctrl-C cancelled whichever transfer started last (possibly an incoming one), then could not be pressed again. | The send uses its own id; a second Ctrl-C stops waiting. | Code review. |

### Not challenged (checkers out of quota), judged real by hand

| Bug | Fix | Check |
|---|---|---|
| Zero-width joiners were refused, so emoji names (`👨‍👩‍👧`) and Persian or Indic names couldn't be sent. | Joiners allowed; direction marks still refused. | `joiners_in_real_names_are_fine` |
| A hidden device still told any stranger its name, system and version. | Hidden devices answer only paired devices. | `hidden_device_does_not_say_hello_to_strangers` |
| In Ask mode, a different offer reusing the id of an accepted-then-failed transfer arrived without asking. | Consent is tied to the exact offer, expires after an hour, and is cleared when the device is forgotten. | `changed_offer_under_the_same_id_asks_again`, `acceptance_is_for_one_exact_offer` |
| Forgetting a device didn't stop a transfer whose offer was still arriving. | Every connection from a paired device is tracked and closed when it is forgotten. | `forgetting_closes_connections_that_have_not_started` |
| CLI `listen`: a retried offer could move another prompt to the front unseen, so "y" answered the wrong prompt. | The retried offer replaces its own entry in place. | Code review. |
| Desktop: a late failure from before a network restart marked the running retry as failed. | Each attempt is numbered; only the latest one's failure counts. | Window check "stale failure ignored" |
| Desktop: double-clicking "Try again" cancelled the retry (the button turns into Cancel under the pointer). | Cancel ignores clicks for 0.6 s after it appears. | Window check "double-click doesn't cancel" |
| Desktop: a pairing cancelled while connecting, that failed before a code, silently declined the next request from that device. | The mark is cleared when the attempt ends. | Window check "next pairing request is shown" |
| Desktop: after a startup failure there was no way to quit or retry from the window. | The error banner has "Try again" and "Quit Sharere". | Window checks "startup failure offers…", "Try again restarts…" |
| Desktop: received text that couldn't be copied still said "Copied to your clipboard", and a second such text replaced the first. | Label follows the result; texts are kept together. | Window checks "uncopied text says Received", "both texts kept" |
| Saved addresses were the announced ones, not the one the authenticated hello actually used, so a spoofed announcement could still end up in `devices.json`. | The address that answered is saved. | Code review. |
| The speed test asked for 4 streams but only 2 were allowed. | 6 bidirectional streams allowed (memory is still bounded per connection). | Code review. |
| On a machine with IPv6 switched off, the fixed port was never used. | The IPv6 socket is optional. | Code review. |
| A renamed device kept its old name in other devices' "Nearby" list unless it was paired. | Unpaired nearby devices are re-greeted about once a minute. | Code review. |

### Found in self-review of the round-2 fixes

| Bug | Fix | Check |
|---|---|---|
| A send refused before it started ("nothing to send") left its id registered, so a retry with that id would inherit its cancel flag. | The registration is always removed when the send returns. | `refused_send_leaves_nothing_behind` |

### Rejected

- **Windows data folder moved from Roaming to Local without migration.** Both skeptics refuted it: no Windows version was ever installed, so there is nothing to migrate.
- **Wire format changed without a new protocol name.** Not a bug while nothing is installed; noted under known limitations.

## Review round 3

Five reviewers read the round-2 fixes; every finding went to two skeptics, and this time all of them ran. **9 problems were upheld by both** (the skeptics rated all of them low), 1 was split (a test's time limit), and nothing was rejected. All were fixed.

Before the round started, two more tests that could not pass on Windows were fixed (`d3f719e`): Windows reports a path through a file as "not found", and older Windows can't create files named `nul` or `com1`.

| Bug | Fix | Check |
|---|---|---|
| In Ask mode, consent expired an hour after a long transfer *started*: if it dropped after that, the retry was asked about again and, with nobody there, declined with no way to resume. | Consent stays valid while the transfer runs and counts its hour from the end of the last attempt. | `running_transfer_stays_accepted_past_the_hour` |
| "Already done" ignored what was offered: editing a file and pressing "Try again" on a finished transfer reported "Sent" without delivering the new version. | The finished-transfer record holds a digest of the offer; a changed offer is received as new. | `changed_offer_after_completion_is_delivered` |
| Spoofed addresses announced next to the real one still reached `devices.json` (and pairing saved announced addresses). | Only the address the hello actually came from is saved, also after pairing. | Code review. |
| An in-process restart still lost the fixed port when a send was scanning or waiting for more than 3 s. | Shutdown stops waiting outgoing sends (after closing connections, so receivers keep partial data). | `stopping_sends_leaves_receives_alone` |
| The bind retry waited 3 s for *any* busy port and never replaced a saved port another program holds. | It only waits for a port this process just released; otherwise it uses a new port at once and saves it. | `busy_saved_port_is_replaced_at_once` |
| CLI: `sharere-cli listen &` was stopped by the terminal ("suspended (tty input)"). | Background terminal reads now fail instead of stopping the process (round 4 made input work again after `fg`). | Verified by hand in a pseudo-terminal: old build "Stopped (tty input)", new one keeps running. Since round 4 also `background_listen_answers_prompts_after_fg`, which fails on the old build (the question never appears). |
| CLI: `pair` kept asking "Same code?" after the other device had declined or left. | The question is dropped when the pairing ends. | Verified by hand: old build exited after 41 s (when its input closed), new one after 10 s. |
| CLI: declining an offer printed "Declined." and then "Transfer cancelled." | The declined event of an offer the user just declined is not reported again. | Code review. |
| Desktop: double-clicking "Try again" on the startup-error banner restarted the node the first click had just started. | The command only starts a stopped node; the buttons are disabled while it runs. | Window check "Try again restarts once" |
| (Split) `offline_device_fails_fast` left about 1 s of slack on a slow CI machine. | The limit is now 20 s (4 s discovery wait + 10 s connect timeout + slack). | — |

## Review round 4

Three reviewers read the round-3 fixes, and each finding went to two skeptics. All five agents ran. Two reviewers found nothing. One finding was upheld by both skeptics, who rated it low (the reviewer said medium). It was fixed.

| Bug | Fix | Check |
|---|---|---|
| CLI: the round-3 fix for `listen &` made a background read fail, and the reader then stopped for good. After `fg` (or Ctrl-Z, `bg`, `fg`) prompts were still shown, but typed answers were ignored: an offer in Ask mode was declined after 2 minutes, and a pairing request could not be confirmed. | While the process is a background job of its terminal, a failed read waits ¼ s and tries again. Only real end of input stops the reader. | `background_listen_answers_prompts_after_fg` and `suspended_listen_answers_prompts_after_fg`: a real pseudo-terminal, interactive bash with job control, a second device asking to pair while the job is in the background, and the answer typed after `fg`. Both fail without the fix (the answer is never read). |

## Review rounds 5 and 6

Round 5: two reviewers read the round-4 fix (`2730fb5`): the stdin reader and the new terminal tests, including whether those tests can run reliably on the CI machines. Round 6: three fresh reviewers re-read every round-3 and round-4 fix (`d3f719e`, `65b0145`, `2730fb5`) in the core, the CLI and the desktop app. All five agents ran and none reported a problem.

### Status of "two clean rounds in a row"

The number of new problems per round: 64, 26, 9, 1, then **0 and 0**. The plan's rule (keep reviewing until two rounds in a row find nothing new) is met.
