# Changelog

All notable changes to Sharere are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Sharere uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) (see
[docs/ROADMAP.md](docs/ROADMAP.md#versioning-rules)).

## [Unreleased]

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

[Unreleased]: https://github.com/Shades3101/Sharere/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/Shades3101/Sharere/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Shades3101/Sharere/releases/tag/v0.1.0
