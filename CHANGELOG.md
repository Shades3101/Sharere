# Changelog

All notable changes to Sharere are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Sharere uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) (see
[docs/ROADMAP.md](docs/ROADMAP.md#versioning-rules)).

## [0.9.2] - 2026-12-31

### Changed
- Through the internet, Sharere now looks for a direct connection for up to
  12 seconds before it sends anything bigger than about 1 MB through a relay,
  and keeps looking while it sends. Before, the search had to compete with
  the file on the relay, and ran only once a minute.
- How a device is reached (over the internet, via relay) is kept up to date:
  from running transfers within seconds, and every 15 seconds while it says
  "via relay". Before, it could stay wrong for a minute or longer.
- Copy diagnostics says whether IPv4 and IPv6 work on this network.

### Fixed
- Settings was taller than the window, so its title and the Save button were
  cut off. The title and buttons now stay in view and the rest scrolls. No
  other dialog can outgrow the window either.
- Settings said pairing needs the same network; since 0.9.0 it can also be
  done with an invite.

## [0.9.1] - 2026-12-29

### Fixed
- Windows: removing Sharere together with its data while its window was open
  could leave the window's cache folder behind. The uninstaller now waits
  until that folder is really gone.

## [0.9.0] - 2026-12-29

### Added
- Pair with someone far away. Until now, pairing needed both devices on the
  same network once. Now one person makes an invite (**Pair with someone far
  away**, or `sharere-cli invite`) and sends it, for example in a chat; the
  other pastes it (or runs `sharere-cli join`). Both then compare the
  6-digit code and confirm, as always. An invite works once, for 10 minutes,
  and five wrong codes close it. Both need this version and **Send over the
  internet** on. Without an open invite, devices that aren't paired are
  refused over the internet exactly as before.
- Settings: **Remove Sharere from this computer**. On a Mac it moves Sharere
  to the Trash, on Windows it starts the uninstaller, and a Linux AppImage
  deletes itself (for the Linux package it shows the command to finish).
  Pairings, settings, logs, this device's key and unfinished downloads are
  deleted too if you tick the box. Received files always stay.

### Fixed
- Windows: "Delete the application data" in the uninstaller left this
  device's key, pairings, settings and logs behind.

## [0.8.2] - 2026-12-29

### Added
- The log now says which way each transfer goes (same network, direct over
  the internet, or via relay), and again when that changes. No addresses
  are logged.

### Fixed
- On slow lines with long delays, losing a lot of data at once could end the
  connection in the middle of a transfer ("too many gaps in stream buffer").
- When that happens anyway, the receiving side now waits for the sender to
  reconnect and resume, instead of showing the transfer as failed.

## [0.8.1] - 2026-12-23

The first version of 0.8 sent to installed apps; see 0.8.0 for what's new.

### Fixed
- Pairing on the same network could be refused at random ("the other device
  isn't accepting pairing right now"), mostly between laptops with several
  network addresses. 0.8.0 was held back because of this.

## [0.8.0] - 2026-12-23

### Added
- Send over the internet. Paired devices can now reach each other on
  different networks. Sharere tries a direct connection first (hole
  punching) and falls back to n0's free public relay servers. Devices on
  the same network still talk directly, at full speed, and work without
  internet. A new setting, **Send over the internet**, is on by default;
  turn it off to stay on your network only. `settings.json` has a new
  `internet` field; settings saved by older versions get the default (on),
  and older versions ignore the field. CLI: `sharere-cli internet on|off`
  saves it, and `--internet on|off` (or `SHARERE_INTERNET`) sets it for one
  run.
- While the setting is on, Sharere publishes which relay server your device
  uses, under its device ID, so paired devices can find it. Your IP address
  and device name are not published. See docs/SECURITY.md.
- The free relays are slow (a few MB/s at best, often less) and limit big
  transfers. Direct connections don't use them for your files.
- Devices show how they are reached: same network, directly over the
  internet, or via relay. Transfers say when they go through a relay, and
  that this is slower. `sharere-cli devices` and `send` show it too.
- Protection against strangers on the internet. A connection through a
  relay from a device that isn't paired is refused before the handshake.
  Connections from internet addresses must prove their address and are
  rate-limited (20 per address and 200 in total every 10 seconds). A device
  that isn't paired can only say hello or pair, and only on the same
  network. At most 16 hellos from unpaired devices run at once.

### Changed
- Pairing only works on the same network. Trying it with a device reached
  over the internet says so.
- Over the internet, long round trips no longer count as "the network is
  slow to respond".

## [0.7.0] - 2026-12-19

### Added
- Right-click > Send with Sharere on every system. macOS: a Service at
  the bottom of Finder's menu (Open With only ever listed Sharere for
  folders, not files). Windows: directly in Explorer's menu for files and
  folders, next to Send to. Linux: in Dolphin, Nemo and Files (Scripts),
  added when Sharere starts. Items selected together go in one send.
- Received files are marked as coming from another computer, like
  downloads. macOS checks a received app or script and asks before it
  first opens; Windows may show SmartScreen for a received `.exe`. Drives
  that can't hold the mark still get the files.
- Each paired device has its own choice: accept its files without asking,
  or ask first. A new pairing asks first, unless you say during pairing
  that it is your own device. Change it from the device's menu
  (**Accept files without asking**), with **Always accept from …** when
  files arrive, or with `sharere-cli trust` / `untrust`. `sharere-cli pair`
  and `listen` ask after pairing, `listen` takes `a` (always) for incoming
  files, and `sharere-cli devices` shows the choice. Only you can change it
  on your computer; nothing the other device sends can.
- `devices.json` has a new `auto_accept` field for each device. Devices
  paired before this version have none and keep accepting without asking.
  Older versions ignore the field, so they still read the file.
- A new file, `ask_first.json`, lists the devices that ask first. If an
  older version saves `devices.json` and drops the new field, those devices
  still ask after you upgrade again.
- docs/SECURITY.md: what Sharere protects, its known gaps, and what must be
  done before sending over the internet.

### Changed
- **Ask before receiving files** now means "ask for every device, even ones
  set to accept automatically".
- The update key's password is read from the macOS Keychain when
  publishing a release. Installer signing is prepared in the release
  workflow and turns on once the signing secrets are set.

## [0.6.0] - 2026-12-19

### Changed
- A new look for the window, now built with React, Tailwind CSS and
  shadcn/ui. Clearer headings (Send to, New devices nearby, Activity), a
  "Received files" button, and a status on every device (Online, Offline,
  Needs update) with a line saying what to do. Every transfer shows its
  state (42%, Sent, Failed, Paused…); failed ones are marked in red and
  finished ones with a tick. Follows the system's light or dark mode.

## [0.5.1] - 2026-12-18

### Fixed
- Updates now install by themselves. Before, only the window looked for
  updates (and only offered them), so Sharere running in the tray with
  the window closed never updated. Now Sharere checks soon after it
  starts and every hour, downloads a newer version in the background
  (checked against the update key, as before), and installs it once no
  transfer is running or waiting for an answer, restarting itself.

## [0.5.0] - 2026-12-18

### Added
- Send what you copied: press ⌘V (Ctrl+V on Windows and Linux) in the
  Sharere window, or choose "Send what I copied" on a device. Files or
  folders copied in Finder or Explorer are sent as they are; an image (a
  screenshot, "Copy image" in a browser) is sent as a PNG file; text is
  sent as a message, as before. With one device online it goes straight
  there; otherwise Sharere asks which device.

## [0.4.1] - 2026-12-17

### Fixed
- On a laptop's own hotspot (Windows Mobile hotspot, say), a paired
  laptop could stay "offline": the hotspot's network announcements didn't
  always reach the other laptop. Sharere now also tries a paired device
  at the network's gateway (the laptop sharing the hotspot is the
  gateway) on that device's usual port, and when a paired device says
  hello, answers it at once where it came from. Paired devices also keep
  a few recent addresses (home Wi-Fi and hotspot), not only the last one.

## [0.4.0] - 2026-12-08

### Added
- Send from the right-click menu: on Windows, Send to › Sharere (any
  files or folders); on macOS, Open With › Sharere. Sharere opens with
  the files picked, ready to choose a device.
- Received files are kept in a folder per device: Downloads/Sharere/
  <device name>/, so you can tell where each one came from. (Files
  received before stay where they are.)

### Fixed
- Windows: the window opened slowly on a PC short of memory, because
  closing it threw away the web view and opening rebuilt it. Closing now
  hides it (kept small while hidden), so it opens at once.

### Changed
- Smoother on a busy computer (Windows): transfer files are read and
  written at low disk priority, so other apps, and Windows loading memory
  back from disk, come first (at full speed when nothing else waits); the
  window asks WebView2 to keep its memory low while it isn't in front; and
  progress reaches the window 4 times a second instead of up to 10.

## [0.3.0] - 2026-12-08

### Added
- A slow transfer says why, under its progress bar, and what helps: other
  apps on either computer using the network heavily (a torrent, say), a
  weak Wi-Fi link, or a network that is slow to respond. Each computer
  checks its own side every 3 seconds during a transfer (link type and
  speed, all traffic on the link compared with the transfer's own,
  round-trip time); the receiving computer tells the sender, so you see
  "Other apps on Acer are using the network (1.3 MB/s)…" on the computer
  you sent from. `sharere-cli` prints the same.

### Fixed
- Resuming after a dropped connection re-read everything already sent
  and received (both sides hash the whole file) before any new data
  moved: gigabytes, which on a busy computer took many minutes. Both
  sides now remember how far they had checked (every 64 MB) while the app
  keeps running, and read only the rest. A file changed in between, or a
  restart, still means reading it in full.
- Re-checking a partly received (or partly sent) file after a reconnect
  ran on the threads that also keep connections going. On a slow or busy
  computer incoming data then piled up unread and out of order until the
  connection failed ("too many gaps in stream buffer"), so a resume could
  fail over and over. The re-check now runs on its own thread.
- Devices that had left the network could stay in Nearby until Sharere
  restarted: the discovery library drops "device left" notices when many
  arrive at once (its queue holds 20). Sharere now checks every minute
  that each listed device is still announced (a local lookup, no network
  traffic) and removes those that aren't.
- Sharere's own automated tests showed their throwaway devices in real
  apps on the same network. Tests now use a separate discovery group
  (`NodeConfig::mdns_service`, or `SHARERE_MDNS_SERVICE`).
- A send gave up for good when a reconnect attempt hung on a busy
  receiver for 10 minutes, without trying again. The 10 minutes now count
  from the last time the receiver answered or data moved.

### Security
- serde_json 1.0.157 (RUSTSEC-2026-0649, -0650, -0659: crafted JSON could
  overflow the stack or skip validation). Sharere only parses JSON it wrote
  itself (settings, the window's messages), so this was low risk.

### Changed
- Protocol: offers carry a `features` field and receivers may send
  `Outcome::Hint` messages during a transfer, only to senders that list
  the feature. Older versions are unaffected in both directions.

## [0.2.2] - 2026-12-08

Includes the changes of 0.2.1, which was never published (its build's
upload to GitHub failed).

### Fixed
- A transfer failed when the connection dropped for more than about 25
  seconds (3 quick retries). The sender now keeps reconnecting and resumes
  as long as data has moved in the last 10 minutes, with pauses growing from
  1 to 20 seconds, and shows "Connection lost, reconnecting…".
- The receiving side reported a dropped connection as "failed" with a
  notification, although the transfer resumes when the sender reconnects.
  It now shows "Connection lost. It continues if … sends it again." and
  keeps what arrived.

### Added
- The log records each transfer's start and end with its size, time and
  speed, and when Sharere quits; crashes are written to `logs/crash.log`
  (included in **Copy diagnostics**).

## [0.2.1] - 2026-12-07 [not published]

### Changed
- Much less background network traffic. Devices publish a short tag of
  their name and version in their network announcement and say hello again
  only when it changes, instead of every minute (each hello costs about
  40 KB). Devices that don't answer are retried after 15 s, 30 s, 1 min,
  then every 2 min instead of every 15 s. Network announcements are asked
  for every 3 s instead of every 0.7 s.
- Less memory while Sharere sits in the tray: the window is closed for real
  (not hidden) and is only created when opened, and not at all when Sharere
  starts at login. Started at login it now uses about 40 MB instead of about
  100 MB on macOS. Reopened windows show what happened meanwhile.

## [0.2.0] - 2026-12-07

### Added
- Version check between devices: each device's greeting now lists the
  protocols it speaks. A device whose Sharere can't receive from this one
  shows **Needs update** (window) or a note (`sharere-cli devices`), and
  sending to it explains which side to update instead of failing.
  Compatible with 0.1.0 in both directions.
- Log file in the data folder (`logs/`, one file per day, last 7 kept), and
  **Copy diagnostics** / **Open logs folder** in Settings.
- On first launch the app asks what to call this device (once; also for
  0.1.0 installs that never set a name). The suggested name on macOS is
  the computer's friendly name, e.g. "Sam's MacBook Pro".
- Automatic updates: the app checks the public releases repository every
  6 hours and offers **Update and restart**; Settings has **Check for
  updates**. Updates are verified against Sharere's signing key before
  they're installed. (0.1.0 must be updated by hand once.)
- Roadmap (`docs/ROADMAP.md`) and this changelog.

### Fixed
- Connecting to a device on an incompatible Sharere said "couldn't reach the
  device… same Wi-Fi"; it now says the versions don't match.
- Restarting right after stopping could briefly find the data folder still
  "in use".

## [0.1.0] - 2026-12-07

First release: sharing between your own laptops on the same network.

### Added
- Windows, macOS and Linux desktop app (Tauri) with tray / menu-bar icon,
  device list, drag-and-drop sending, progress, notifications and settings.
- `sharere-cli` command-line tool: `listen`, `pair`, `send`, `devices`,
  `forget`, `bench`.
- Discovery on the local network (mDNS), one-time pairing with a 6-digit
  code, and only paired devices allowed to send.
- Files, folders and text over encrypted QUIC (iroh), 4 parallel streams,
  blake3 checks, automatic resume, safe file names on every OS.
- Installers: Windows (NSIS, adds a firewall rule for Sharere on all network
  types), macOS (.dmg), Linux (.deb, AppImage), built by GitHub Actions and
  attached to the GitHub release.

### Security
- Bug check before release: 6 review rounds, fuzzing, stress and property
  tests, dependency scan. See [docs/BUGCHECK.md](docs/BUGCHECK.md).

[Unreleased]: https://github.com/Shades3101/Sharere/compare/v0.5.1...HEAD
[0.5.1]: https://github.com/Shades3101/Sharere/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/Shades3101/Sharere/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/Shades3101/Sharere/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/Shades3101/Sharere/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/Shades3101/Sharere/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/Shades3101/Sharere/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/Shades3101/Sharere/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/Shades3101/Sharere/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Shades3101/Sharere/releases/tag/v0.1.0
