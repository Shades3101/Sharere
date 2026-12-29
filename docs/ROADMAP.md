# Roadmap

The goal is AirDrop-style sharing that works between all your laptops on
Windows, macOS and Linux, and does a few things AirDrop can't.

## Where Sharere stands against AirDrop

| AirDrop | Sharere 0.1.0 |
|---|---|
| Built into the system (Share menu, Finder, right-click) | Its own window and tray |
| Works without shared Wi-Fi (Apple's peer-to-peer Wi-Fi link) | Needs the same Wi-Fi |
| Receive from "Contacts only / Everyone for 10 minutes / Off" | Paired devices only, plus a visibility switch |
| Preview and Accept/Decline | Ask mode for paired devices |
| iPhone and iPad | Laptops only |

Apple's peer-to-peer Wi-Fi link isn't available to other apps. Sharing
without a shared network will come from internet sharing (Phase 2) or a
phone hotspot.

## Where Sharere aims to be better

- **Every desktop OS**: Windows, macOS and Linux.
- **Resume**: interrupted transfers continue instead of starting over (done).
- **Says why it's slow**: other apps using the network, weak Wi-Fi or a
  congested network, measured on both computers (0.3.0). Next:
  prioritise Sharere's small acknowledgement packets on Wi-Fi, if a test
  shows it helps (Windows may ignore the setting on home PCs; macOS needs
  a change in iroh).
- **Queue for offline devices**: send now, delivered when the laptop wakes up.
- **Shared clipboard** between paired laptops (opt-in).
- **Several devices at once**, and a history with re-send.
- **Phones without an app**: a QR code opens a page in the phone's browser.
- **Anywhere**: internet sharing, still end-to-end encrypted (Phase 2).
- **Drop folder**: files put in a chosen folder go to a chosen laptop.
- **No account, open source, scriptable** (`sharere-cli`).

## Releases

Before 1.0, a minor release (0.x.0) can add features or make breaking
changes; a patch release (0.x.y) only fixes bugs.

| Version | Contents |
|---|---|
| **0.1.0** (released) | Same Wi-Fi, pairing, files, folders, text, resume, Windows/macOS/Linux installers |
| **0.2.0** (released) Foundations | Protocol version check with a clear "update the other laptop" message, auto-update from GitHub releases, log file and "Copy diagnostics", ask for a device name on first launch |
| **0.3.0** (released) Says why it's slow | Slow transfers say why (other apps using the network, weak Wi-Fi, a congested network) on both computers; resuming doesn't re-read what was already checked; gone devices leave Nearby |
| **0.4.0** (released) Feels native | Windows right-click "Send to" and macOS Open With; a folder per sending device; the Windows window opens at once. Next (0.4.x): Linux file-manager action, notifications with Open / Show in folder |
| **0.5.0** AirDrop-style receiving | "Paired only / Everyone for 10 minutes / Off", Accept with previews, device icons |
| **0.6.0** Better than AirDrop | Queue for offline devices, send to several devices, transfer history |
| **0.7.0** | Shared clipboard (opt-in) |
| **0.8.0** (released) Phase 2 | Internet sharing through relays |
| **0.9.0** Anyone, anywhere | Pairing with someone on another network, with a one-time invite |
| **0.10.0** | Phones through the browser (QR code) |
| **1.0.0** | Signed and notarized installers, a stable protocol promise, full docs |

## Versioning rules

Sharere follows [Semantic Versioning](https://semver.org).

- **Public interface**: what other installs, scripts and older versions
  depend on:
  - the network protocol between devices;
  - `sharere-cli` commands, options and output meant for scripts;
  - the settings and data files.

  After 1.0, breaking any of these needs a major release. Before 1.0 it
  needs a minor release.
- **One version number** for the app, the command-line tool and the
  installers: `version` in the workspace `Cargo.toml`. The release workflow
  refuses a `vX.Y.Z` tag that doesn't match it.
- **Protocol versions are separate** from app versions. Each protocol has its
  own name (`sharere/send/1`). An incompatible change gets a new name, and the
  previous one stays supported for at least one minor release, so laptops can
  be updated one at a time.
- **Data files are migrated**, never silently reset: an update must keep
  pairings and settings.
- **CHANGELOG.md** records every release, in the
  [Keep a Changelog](https://keepachangelog.com) format.
