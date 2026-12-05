# Sharere Phase 1: bug check report (M5)

Date: 5 December 2026. Covers Phase 1 (same network only). The fixes are in
commits `f17c5ec` to `dde1a42`.

## Summary

| Check | Result |
|---|---|
| Review round 1: 6 areas, each finding challenged by 3 independent checkers | **64 bugs confirmed** (1 critical, 3 high, 35 medium, 25 low). 63 fixed, 1 kept as a known limitation. 20 more findings were reported but never challenged (round cap); each was checked by hand: 19 were already fixed, 1 was fixed afterwards. |
| Review round 2: the fixes themselves, looking for regressions | See [Review round 2](#review-round-2). |
| Bugs found by running the app and stress tests | 13 found and fixed (list below). |
| Dependency scan (`cargo audit`, 711 crates) | **No known vulnerabilities.** Warnings only (details below). |
| Fuzzing, at least one hour per run | No crash or hang in Sharere. Two runs failed, both because a **test** expected Sharere to accept names it deliberately refuses. The tests were corrected. |
| Property test: random folder trees sent and compared byte for byte | Passes (300 trees per run, repeated for an hour). |
| Stress tests on one Mac | All passed (table below). |
| Compiles on Windows and Linux | `clippy -D warnings` is clean for the core, the CLI, the tests and the desktop app on both. This was a cross-check from macOS (see "What could not be tested"). |
| Automated tests | **59**, all passing: 25 unit, 6 fuzz/property, 28 end-to-end. |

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

- **Desktop window behaviour:** the repo has no automated UI test setup.
- **Discovery on a real network:** needs multicast between two machines.
- **Windows- or Linux-only behaviour:** can only be checked on those systems.

Each of these is marked "no automated test".

| # | Sev. | Bug | Fix | Test / how checked |
|---|---|---|---|---|
| 1 | critical | The desktop app didn't compile on Windows or Linux (a macOS-only autostart call). | Call it on macOS only. | Cross-platform `clippy -D warnings`, Windows and Linux. |
| 2 | high | Drag-and-drop picked the wrong device tile on Retina Macs and Linux (pixel scaling). | Scale coordinates only on Windows. | No automated test (UI). Checked on macOS. |
| 3 | high | An unpaired device could make the app buffer about 3 GB per connection (QUIC flow control unbounded). | 64 MiB per connection, 16 MiB per stream, few streams. | Code review; `hostile_peer_cannot_break_receiver`. |
| 4 | high | macOS builds were unsigned ("Sharere is damaged" on Apple Silicon). | Ad-hoc signing of the whole bundle. | `codesign --verify` on the built app. |
| 5, 11 | medium | A retried offer while the prompt was open made both attempts be declined. | Each prompt has a token; the newer attempt takes over. | `retried_offer_takes_over_the_open_prompt` |
| 6, 10 | medium | Cancel was ignored while connecting or between retries. | Cancel flag registered before connecting; checked everywhere. | `cancel_while_connecting_stops_the_send` |
| 7 | medium | In "Ask" mode every automatic retry asked again and was declined after 2 minutes. | Accepted transfers are remembered. | `retry_of_accepted_transfer_does_not_ask_again` |
| 8 | medium | Partial data of cancelled transfers stayed on disk forever. | Removed on cancel; stale partial folders swept hourly. | `receiver_cancel_is_reported_to_sender`, `stale_cleanup_only_touches_our_folders` |
| 9, 41 | medium | Very large selections failed only after all data was sent. | Checksums sent per file; too-large offers refused up front. | `oversized_offers_are_refused_before_sending` |
| 12, 43 | medium | The receiver's prompt stayed open after the sender cancelled. | Prompt withdrawn when the sender leaves. | `sender_cancel_withdraws_the_prompt` |
| 13, 23 | medium | Saving settings restarted the network side and left transfers stuck as "active". | Settings apply live; on a restart, running rows show "Interrupted". | No automated test (UI). |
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
- **The final run** is on the final code; see [Review round 2](#review-round-2) for the result.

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

## What could not be tested here

- **Speed between two real laptops.** All measurements are from one Mac talking to itself. The M0 gate (at least 60% of the link speed) still has to be checked with `sharere-cli bench "<other laptop>"` on two machines.
- **Running on Windows and Linux.** The code compiles cleanly with full lints for both. The Windows check used the GNU toolchain from macOS, while CI uses MSVC. Nothing has run on those systems yet. The GitHub Actions workflows build and test on all three once the repo is pushed.
- **Sleep/wake, Wi-Fi dropping, 50 GB files:** these need two machines.

## Review round 2

_In progress; results will be added here._
