# Sharere

AirDrop-style file sharing between your own laptops: Windows, macOS and Linux.
Open Sharere on two laptops on the same Wi-Fi, pair them once, then drag files
onto the other laptop to send them. On the same network, transfers go
directly between the laptops at full network speed. Paired laptops can also
send to each other from different places, over the internet. Everything is
end-to-end encrypted.

## Using it

1. **Install Sharere on each laptop** (see *Installers* below) and open it.
   It lives in the menu bar (macOS) or system tray (Windows/Linux). Closing the
   window keeps it running.
2. **Pair once.** The other laptop appears under **Nearby**. Click **Pair**.
   Both screens show the same 6-digit code. Check that it matches and click
   **Codes match** on both. If the other laptop is yours, also tick
   **This is my own device**: its files then arrive without a question.
   Otherwise Sharere asks you before taking files from it.
3. **Send.** Drag files or folders onto a device, or click the device and
   choose *Send files…*, *Send a folder…* or *Send what I copied*. The tray
   menu also has **Send files to ▸**. Or copy something (files, an image, a
   screenshot or text) and press **⌘V** (**Ctrl+V**) in the Sharere window.
   Or right-click them where they are:
   - **macOS:** **Send with Sharere** at the bottom of the menu (or under
     *Quick Actions* or *Services*). If it doesn't show up, turn it on in
     System Settings › Keyboard › Keyboard Shortcuts › Services, or log out
     and back in. For folders, **Open With › Sharere** works too.
   - **Windows:** **Send with Sharere**, or **Send to › Sharere** (on
     Windows 11 both are under *Show more options*).
   - **Linux:** **Send with Sharere** in Dolphin (KDE) and Nemo
     (Cinnamon), and under **Scripts** in Files (GNOME). Sharere adds these
     for you when it starts.

   Sharere then asks which device to send them to.

Received files go to `Downloads/Sharere`, in a folder named after the device that sent them. You can change the folder in Settings.
Received text is copied straight to your clipboard.

### Settings

- **This device's name**: what your other laptops see.
- **Ask before receiving files from every device**: off by default. Only
  paired devices can send to you, and each paired device has its own choice
  (see below). Turn this on to be asked every time, even for devices set to
  accept without asking.
- **Visible to my devices on this network**: turn this off on public Wi-Fi.
  While it is off, Sharere stays silent towards unknown devices and refuses
  pairing requests; your already-paired devices still work.
- **Send over the internet**: on by default. Your paired laptops can reach
  each other on different networks (home and office, say). See below.
- **Open Sharere when I log in**.

Changing *Visible* or *Send over the internet* restarts Sharere's network
side. If a transfer is running, Sharere asks first. A stopped send can be
sent again and continues where it left off.

### Sending over the internet

- Pair first: on the same Wi-Fi (above), or with an invite if you are in
  different places:
  1. One of you clicks **Pair with someone far away › Make an invite** and
     sends the text to the other, for example in a chat. Send it only to the
     person you want to pair with.
  2. The other clicks **Pair with someone far away**, pastes it and clicks
     **Join**.
  3. Both screens show a 6-digit code. Compare it on a call or in a message,
     and click **Codes match** on both.

  An invite works once, for 10 minutes, while Sharere stays open. On the
  command line: `sharere-cli invite` and `sharere-cli join <invite>`.
- After that, a paired laptop on another network shows as online. The
  device shows how it is reached: *Online* (same network), *Online · over
  the internet* (a direct connection), or *Online · via relay*.
- Sharere tries a direct connection first. When the networks don't allow
  one, the files go through a relay server run by n0 (the makers of iroh).
  It is free and public. Relayed transfers are much slower than on the same
  network: often a few MB/s or less. Sharere says so while it sends.
- The relay can't read your files: they are encrypted end to end. It does
  see your device ID, your IP address, when you are online, and how much
  data goes to which device. Sharere also publishes which relay your device
  uses, signed and listed under its device ID, on n0's lookup server, so
  your other laptops can find it. Your IP addresses are not published there.
- Only paired devices get through. Other devices are refused before they
  can say anything, and they never get a direct connection.
- Turn it off to stay on your network only: nothing is published and no
  relay is used. `sharere-cli internet off` does the same; `--internet off`
  does it for one run.

Each paired device has **Accept files without asking** in its menu (click
the device). A new pairing starts with it off, unless you ticked *This is my
own device*. When files arrive from a device that asks, the question also
offers **Always accept from …**. Devices paired with an older version keep
accepting without asking, as before.

Settings also has **Quit Sharere** (useful on Linux desktops without a tray).

Only one copy of Sharere can run per computer (the app *or* the `sharere-cli`
command-line tool); use `--data-dir` to run a separate test identity.

### If a laptop doesn't show up

- Both laptops must have Sharere open and be on the **same Wi-Fi**. Guest and
  public networks often stop devices from seeing each other.
- **macOS:** allow Sharere in *System Settings › Privacy & Security › Local Network*.
- **Windows:** the installer lets Sharere through Windows Firewall on every
  network type (home, work and public) when it has administrator rights.
  Otherwise, allow Sharere when Windows asks, and tick *Public networks* too
  if you use it on public Wi-Fi. This is safe: only paired devices can send.
- Still stuck? *Settings › Copy diagnostics* copies a report (versions,
  devices, recent log) to paste wherever you're getting help. The log files
  themselves are under *Settings › Open logs folder*.
- Once two laptops are paired, Sharere remembers where it last saw the other
  one and tries that address directly. Paired devices can still be found on
  networks that block discovery.

## How it works

| Piece | What it does |
|---|---|
| `crates/sharere-core` | All the logic, without any UI. It runs one [iroh](https://iroh.computer) QUIC endpoint per device and finds other devices with mDNS (`_sharere._udp.local`). With *Send over the internet* on, it also uses n0's public relays and n0's address lookup. |
| `crates/sharere-cli` | The `sharere-cli` command-line tool: `listen`, `pair`, `send`, `devices`, `trust`, `untrust`, `forget`, `internet`, `bench`. |
| `apps/desktop` | The Tauri 2 desktop app. The window is only for display. File data never goes through it. |
| `apps/desktop/web` | The window: React, TypeScript, Tailwind CSS and [shadcn/ui](https://ui.shadcn.com), built with Vite into `apps/desktop/dist`, which the app embeds. |

- **Identity:** each laptop generates an ed25519 key on first run. Its public
  key is the device ID, and the key authenticates every connection (TLS 1.3).
- **Pairing** (`sharere/pair/1`): the devices exchange random numbers using
  commit/reveal, so no one can rig the result. Both sides then show
  `blake3(ids ‖ nonces) mod 10⁶`, and a device is saved only if both users
  confirm. Devices that aren't paired are disconnected before any file
  protocol message is read.
- **Transfer** (`sharere/send/1`):
  1. The sender sends an Offer.
  2. The receiver replies Accept, with resume offsets.
  3. The files travel over 4 parallel QUIC streams.
  4. Both sides hash every file with blake3.
  5. Files are written to `.partial/`, checked, and then moved into place. A
     name that already exists gets ` (1)` added.
  6. Interrupted transfers resume automatically.
- **Safety checks** on every received path:
  - paths that could leave the download folder (absolute paths, `..`, drive
    letters) are rejected;
  - names invalid on any OS (`CON`, `a:b`, a trailing dot) are rejected;
  - names that differ only in case (or only in how accents are encoded) are
    rejected, and a received file never replaces another;
  - names with text-direction or other invisible characters (used to
    disguise `.exe` as `.pdf`) are rejected; the joiners that emoji and
    some languages (Persian, Hindi…) need are fine;
  - control messages have a size limit;
  - there must be enough free disk space before a transfer is accepted.

### Received files are marked like downloads

Sharere marks every file it receives as coming from another computer, the
same way a browser or AirDrop does. Your system then checks the file before
it is opened:

- **macOS:** the first time you open a received app or script, macOS checks
  it and asks you first.
- **Windows:** a received `.exe` may show a SmartScreen warning, and Office
  opens received documents in Protected View.
- **Linux:** there is no such check, so nothing is marked.

Some drives (FAT32, exFAT, many network shares) can't hold the mark. The
files are still saved, but unmarked, and your system won't check them. Sharere
only notes this in its log, so if your receive folder is on such a drive, be
careful opening apps and scripts from it.

### What gets left out, and limits

- Inside a folder you send, Sharere skips links, special files, files it
  can't read, and names another operating system couldn't store. It tells
  you what was skipped. The rest is sent.
- One send can hold up to 500,000 files. Send bigger trees in parts.
- Large files, and every file of a small transfer, are forced onto the disk
  before the sender sees "Sent". In transfers of many small files, the
  operating system writes them out by itself within seconds.
- If the receiving laptop restarts in the middle of a transfer, the sender
  resumes where it stopped. Cancelling removes the half-received data.

Measured on one Mac with both ends on the same machine, so they share the
same CPU: about **95 MB/s** for a 1 GB file including disk writes and
verification. That is faster than typical Wi-Fi.

What was tested, what was found and fixed, and what is still untested:
[docs/BUGCHECK.md](docs/BUGCHECK.md).

How Sharere stays secure, and its known gaps: [docs/SECURITY.md](docs/SECURITY.md).

## Building from source

Prerequisites: [Rust](https://rustup.rs) (stable), [Node.js](https://nodejs.org)
20.19 or newer, and the Tauri CLI
(`cargo install tauri-cli --version "^2.13" --locked`). On Linux you also need
the WebKitGTK development packages:

```sh
sudo apt-get install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev libxdo-dev libssl-dev librsvg2-dev
```

The app embeds the built window, so build it once before any `cargo` command
(`cargo tauri build` and `cargo tauri dev` do this themselves):

```sh
(cd apps/desktop/web && npm ci && npm test && npm run build)

cargo test --workspace                 # unit + end-to-end tests
cargo run -p sharere-desktop           # run the desktop app
cargo run -p sharere-cli -- listen     # or use the command line

cd apps/desktop/src-tauri
CI=true cargo tauri build              # installers for the current OS
cargo tauri dev                        # the app with the window live-reloading
```

### Installers

| OS | Output | Notes |
|---|---|---|
| macOS | `target/release/bundle/dmg/Sharere_*.dmg` | Not notarized. After dragging it to Applications, the first launch needs **System Settings › Privacy & Security › Open Anyway** (macOS 15+), or run `xattr -dr com.apple.quarantine /Applications/Sharere.app`. Notarizing needs an Apple Developer account. |
| Windows | `target/release/bundle/nsis/Sharere_*-setup.exe` | Adds a Windows Firewall rule for Sharere on all network types. |
| Linux | `.deb` and `.AppImage` in `target/release/bundle/` | For the tray icon on GNOME, install the *AppIndicator* extension. |

You can only build each installer on its own OS. The **Build installers**
GitHub Actions workflow (`.github/workflows/release.yml`) builds all of them:
see *Releases and updates* below.

### Removing Sharere

Settings > **Remove Sharere from this computer**. Tick the box to also delete
pairings, settings, logs, this device's key and unfinished downloads; received
files always stay. On Windows, Settings > Apps works too and has the same
choice (unfinished downloads stay in `.partial` in the download folder). If
you installed the Linux package, finish with `sudo apt remove sharere`.

By hand, that data is in `~/Library/Application Support/Sharere` (Mac),
`%LOCALAPPDATA%\Sharere` (Windows) or `~/.local/share/Sharere` (Linux).

### Releases and updates

Sharere follows [semantic versioning](docs/ROADMAP.md#versioning-rules).
To release:

1. Set `version` in the workspace `Cargo.toml`, and move the changelog's
   *Unreleased* section under that version.
2. Commit and push to `main`, then start the build:
   `gh workflow run release.yml --ref main -f version=X.Y.Z`. It refuses a
   version that doesn't match `Cargo.toml`, has no changelog section or was
   already released, then builds every installer and update file and creates
   the `vX.Y.Z` tag and release. (Releases run from `main` so each one
   reuses the previous one's compiled dependencies.)
3. When it has finished, run `scripts/publish-release.sh vX.Y.Z`. It signs
   the update files, writes `latest.json` and publishes everything to the
   public [sharere-releases](https://github.com/Shades3101/sharere-releases)
   repository. Installed apps (0.2.0 and later) check it every hour and
   offer **Update and restart**.

The apps only install updates signed with Sharere's update key. The key
never leaves the computer that publishes: `~/.tauri/sharere-updater.key`,
not in the repository and not on GitHub. Its password lives in the macOS
Keychain, not in a file next to the key. Add it once (it asks for the
password):

```sh
security add-generic-password -s sharere-updater-key-password -a sharere -w
```

`publish-release.sh` reads it from there. It still reads the old
`~/.tauri/sharere-updater.password` file if the Keychain doesn't have it,
with a warning: once the password is in the Keychain, delete that file.

**Keep an offline backup of the key and its password**, for example both
in a password manager: without them, installed apps can't be updated
automatically and need a manual reinstall.

The installers themselves can also be signed (a Developer ID for macOS, a
code-signing certificate for Windows), so macOS and Windows stop warning on
first install. The workflow is ready for it; see
[docs/SIGNING.md](docs/SIGNING.md).

### Trying it with the command line

```sh
# laptop A
sharere-cli listen
# laptop B
sharere-cli devices            # find laptop A
sharere-cli pair "Laptop A"    # confirm the code on both, then say if it's yours
sharere-cli send "Laptop A" ~/Movies/video.mp4 ~/Documents/Project
sharere-cli bench "Laptop A"   # raw network speed
```

`sharere-cli devices` shows, for each paired device, whether it asks before
accepting files. `sharere-cli trust "Laptop A"` accepts its files without
asking; `sharere-cli untrust "Laptop A"` asks first again. When `listen` asks
about incoming files, answer `a` to accept them and every later offer from
that device. `listen --ask` asks for every device.

To run two copies on one machine for testing, give each its own
`--data-dir`.
