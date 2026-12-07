# Changelog

All notable changes to Sharere are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Sharere uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) (see
[docs/ROADMAP.md](docs/ROADMAP.md#versioning-rules)).

## [Unreleased]

### Added
- The log records when Sharere quits, and crashes are written to
  `logs/crash.log` (included in **Copy diagnostics**), so a Sharere that
  stopped can be told apart from one that crashed.

## [0.2.1] - 2026-12-07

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

[Unreleased]: https://github.com/Shades3101/Sharere/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/Shades3101/Sharere/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/Shades3101/Sharere/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Shades3101/Sharere/releases/tag/v0.1.0
