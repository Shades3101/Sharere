# Security

How Sharere keeps your files safe, what it doesn't protect against yet, and
what must happen before it works over the internet. This is for the owner and
for anyone who changes the code. Line numbers point at the code as of this
writing; they will drift.

## What we protect, and from whom

**What we protect:**

- **Files in transit:** nobody else should read or change them on the way.
- **Files on disk:** a peer must not write outside the download folder or
  overwrite your files.
- **Device keys:** `secret.key` in the data folder *is* the device. Whoever
  has it can act as that laptop.
- **The update channel:** installed apps download and run updates. A fake
  update would run on every laptop.

**Who we protect against:**

| Who | What they can do today |
|---|---|
| A stranger on the same Wi-Fi | See that a Sharere device is there and its name. Try to pair (you must confirm a code). Can't send files or read traffic. |
| A paired device you don't fully trust | Offer you files; you're asked first unless you set it to accept without asking. Can't write outside its folder in your downloads. |
| Malware already on a laptop | Everything the user can do: read `secret.key`, read received files, send files. Sharere can't defend against this. |
| Someone who steals a laptop | Use its key to send to your other devices until you forget it on them. Disk encryption (FileVault, BitLocker) is the real defense. |
| Someone who takes over the GitHub account or the release machine | Publish a bad installer. Publish a bad update only if they also have the update key and its password. |

## What's in place today

**Device identity and encryption.** Each laptop makes an ed25519 key on first
run (`crates/sharere-core/src/identity.rs:26`). Its public half is the device
ID. Every connection is iroh QUIC, which uses TLS 1.3 and checks both device
keys, so traffic is encrypted and each side knows who the other is. iroh
does the TLS and the key check itself; Sharere hands it the device key at
`crates/sharere-core/src/node.rs:314` (`.secret_key(...)`).

**`secret.key` permissions.** On macOS and Linux the key is written readable
only by you (mode 0600), through a temporary file so a half-written key is
never left behind (`identity.rs:36-50`, test at `identity.rs:63-74`). On Windows
the file gets the folder's normal permissions; nothing extra is set.

**Pairing.** Devices pair once with a 6-digit code
(`crates/sharere-core/src/pairing.rs`):

- Commit/reveal: the starting device commits to its random number before it
  sees the other one, so neither side can pick the code
  (`pairing.rs:10-12`, `:183`, `:268`).
- The code is `blake3(ids, nonces)` reduced to 6 digits (`pairing.rs:73`).
  Both users must confirm it; it times out after 2 minutes (`pairing.rs:48`).
- Slowing down guessing: the responder always waits 1 second before
  revealing, and doubles the wait (up to 30 seconds) after each attempt that
  was dropped before the reveal (`pairing.rs:55-58`, `:257-261`). Only a
  completed pairing resets it (`pairing.rs:279-281`). This wait is one counter
  for the whole device (`shared.rs:137`), not per peer.
- Only one pairing at a time, for the whole device (`pairing.rs:251`), and none while hidden
  (`pairing.rs:243-246`).

**Paired devices only.** The file protocol and the benchmark protocol sit
behind `PairedOnly`, which closes the connection before reading any message
if the peer isn't paired (`node.rs:1126-1150`, wired at `node.rs:384-395`).

**Limits for unpaired peers.** The only things an unpaired device can reach
are the hello and pairing protocols:

- Hello: at most 512 bytes, 5 seconds total (`hello.rs:23-26`).
- Pairing: messages at most 1 KB, 10 seconds per step (`pairing.rs:52-54`).
- Discovery: this device sends at most 8 hellos at once and tracks at most
  64 unpaired devices (`node.rs:51-53`), so a flood of fake mDNS notices
  can't use up memory. These limits are for hellos this device sends out.
  Incoming hellos are limited only by size and time; there is no cap on how
  many run at once. That's fine on a LAN, but not online (see Phase 2).

**Safe file names.** Every path a peer sends is checked
(`crates/sharere-core/src/sanitize.rs`): no `..`, no absolute paths, no
Windows reserved names like `CON` (`sanitize.rs:20`), no invisible
characters that could hide a file type (`sanitize.rs:29`), and length and
depth limits (`sanitize.rs:13-17`).

**No overwriting.** Files land in `.partial/` first and are moved into place
only after the check below. A name that already exists gets ` (1)` added
(`crates/sharere-core/src/transfer.rs:1462-1470`, `unique_name` at `:1594`).
Each device's files go into a folder named after it inside the download
folder (`transfer.rs:1235`, name cleaned by `sanitize.rs:140`).

**Checksums.** Both sides hash each file with blake3. If the hashes differ,
the partial file is deleted and the transfer fails (`transfer.rs:1433-1437`).
This catches corruption; the encryption already stops tampering.

**Signed updates.** Updates are signed with a minisign key. The app only
installs an update whose signature matches the public key built into it
(`apps/desktop/src-tauri/tauri.conf.json:61`, checked by the Tauri updater
in `apps/desktop/src-tauri/src/update.rs:25-75`). The app checks 30 seconds
after it starts and then every hour, also with the window closed, and
installs a verified update once no transfer is running
(`update.rs:13-16`, `:47-84`). `scripts/publish-release.sh` signs the files
locally, so the key never goes to GitHub; the key's password is read from
the macOS Keychain, and a password file is only a fallback with a warning
(`publish-release.sh:26-45`).

**Visibility.** With "Visible" off, the device stops announcing itself on mDNS
(`crates/sharere-core/src/settings.rs:83`), answers hellos only from paired
devices (`hello.rs:161`), and refuses pairing (`pairing.rs:243-246`).

**LAN only.** Relays are turned off (`node.rs:315-316`). Today Sharere only
talks to devices on the same network.

**Received files are marked as downloaded.** Every received file, inside
folders too and in each device's own folder, gets the mark browsers give
downloads, so the system checks it before it first opens
(`crates/sharere-core/src/quarantine.rs`, called once per finished file at
`transfer.rs:1494-1501`). This covers files and images sent with "Send
what I copied": they arrive like any other file. On macOS it's the
`com.apple.quarantine` attribute with the flags browsers use (`0081`,
`quarantine.rs:25`, `:56-74`): Gatekeeper checks a received app or script
and asks before it first opens. On Windows it's the Mark of the Web, a
`Zone.Identifier` stream with `ZoneId=3` (`quarantine.rs:52`, `:77-82`), so
SmartScreen and Office Protected View treat the file as from the internet.
Limits: Linux files aren't marked (there's no common mark;
`quarantine.rs:84-87`). Drives that can't hold the mark, such as FAT/exFAT
USB drives and many network shares, still get the files, unmarked; this is
logged once per transfer (`transfer.rs:1515-1517`).

**Each paired device asks first unless you trust it.** Every paired device
has its own "Accept files without asking" choice (`auto_accept` in
`devices.json`, `crates/sharere-core/src/store.rs:28-33`). A new pairing asks
first unless you tick "This is my own device" while confirming the code
(`pairing.rs:140-151`). Only your own answer counts; nothing the other
device sends can change it. You can change it later from the device's menu,
with "Always accept from …" when files arrive, or with `sharere-cli trust` /
`untrust` (`node.rs:563-570`). The receiver checks it for every offer
(`transfer.rs:931-932`, `:983-984`). "Ask before receiving" in Settings
still asks for every device, even ones set to accept without asking.
Devices paired before this existed have no `auto_accept` field and keep
accepting without asking; devices set to ask are also listed in
`ask_first.json`, so an older version rewriting `devices.json` can't
silently turn asking off (`store.rs:40-60`, `:188-189`).

**Installer signing is prepared.** `release.yml` signs the macOS app and the
Windows installer when the signing secrets are set (see
[SIGNING.md](SIGNING.md); `.github/workflows/release.yml:104-170`), and only
runs from `main` (`release.yml:43`).

## Known gaps

**Installers aren't signed yet.** Until an Apple Developer account and a
Windows code-signing certificate exist, the macOS app isn't notarized and
the README tells people how to get past the warning. So a first install
can't be checked the way updates are.

**Back up the update key.** Keep an offline copy of
`~/.tauri/sharere-updater.key` and its password: losing it means installed
apps can never update again.

**The device name is broadcast on the network.** While visible, anyone on the
Wi-Fi can learn the device name (on macOS, the Computer Name, often
"Sam's MacBook Pro"), the OS, the app version, and the device ID
(`hello.rs:1-4`, `node.rs:1199`). The device ID never changes, so it can be
used to recognize the same laptop on other networks. Turn "Visible" off on
public Wi-Fi, or pick a name without your real name.

**A stolen laptop can still send.** Its key stays valid until you forget it.
Forgetting removes the device from `devices.json` and from the saved
addresses (`node.rs:573-581`, `store.rs:119`). The other side is not told.
Because `PairedOnly` checks the receiver's own list, forgetting a device on
a laptop is enough to stop it sending *to that laptop*. There is no way to
revoke a key everywhere at once: forget the stolen laptop on each of your
other devices.

## Phase 2: sending over the internet

Phase 2 is planned, not built. Sharere uses iroh 1.6.0 (see `Cargo.lock`).
Notes from iroh's docs; things marked *unverified* need checking against
the iroh 1.6 code before relying on them.

**Relays.** When two devices can't connect directly, traffic goes through a
relay. Relays "cannot read any of the traffic they handle; it's encrypted
end-to-end" ([iroh relays](https://docs.iroh.computer/concepts/relays)).
A relay still sees which device IDs talk, when, how much, and from which IP
addresses (*unverified*; the docs don't say, but a relay has to route by ID
and sees connecting IPs).

**Public vs self-hosted relays.** n0's public relays are free, rate-limited,
have no uptime promise, and are described as "suitable for development and
testing". A relay can be self-hosted with the open-source relay binary
([iroh relays](https://docs.iroh.computer/concepts/relays)). Self-hosting
keeps the metadata above off a third party's servers, at the cost of running
a server.

**Direct connections expose IPs.** Devices swap network details through the
relay to try a direct path ([iroh relays](https://docs.iroh.computer/concepts/relays)).
So a peer learns your public IP address, and roughly where you are. Only
paired devices should get this far (*unverified* whether iroh shares
addresses before the app decides to accept; check).

**Finding devices.** By default iroh publishes a signed record to n0's DNS
server (pkarr), keyed by device ID, holding at least the home relay URL;
direct IP addresses can be included. An opt-in option uses the BitTorrent
Mainline DHT ([iroh address lookup](https://docs.iroh.computer/concepts/discovery)).
Someone must know a device ID to look it up, but the ID never changes, so
anyone who has it can watch which relay (and maybe which IP) the laptop uses
over time. Options: publish only the relay URL, use a self-hosted DNS
server, or skip public lookup and share addresses only between paired
devices.

**Strangers on the internet.** Today only nearby devices can try to connect.
Online, anyone can. Hello and pairing must not be open to the whole
internet:

- Pairing prompt spam: anyone could pop up pairing requests. Only accept
  pairing for a short window the user opens, or with a code or ticket the
  user shares first.
- Pairing lock-out: the slow-down and the one-at-a-time lock are already
  global. That stops guessing, but a stranger could drop attempts over and
  over, keep the wait at 30 seconds and hold the lock, so your own devices
  can't pair. Add per-IP and per-ID limits too, or only allow pairing in a
  window the user opens.
- Connection limits: today nothing caps how many incoming hello
  connections run at once. Cap unpaired connections in total and per IP, and
  drop them fast. Check what iroh 1.6 offers for refusing connections
  before the handshake (*unverified*).

### Before Phase 2 ships

- [ ] Hello and pairing closed to the internet by default; pairing only in a
      window the user opens, or via a shared ticket.
- [ ] A cap on incoming unpaired connections, in total and per IP.
- [ ] Per-IP and per-ID pairing limits, so a stranger can't keep the global
      pairing wait high or hold the pairing lock.
- [ ] Decide what's published (relay URL only? IPs?) and where (n0 DNS,
      self-hosted, or nowhere). Write it down in this file.
- [ ] Decide on relays: self-hosted or a paid plan, not the public test
      relays.
- [ ] Check what a relay and an unpaired peer learn, against the iroh 1.6
      code. Remove the *unverified* marks above.
- [x] Per-device "ask first" and download marking shipped.
- [ ] A way to tell paired devices that a key is retired (for stolen
      laptops), or at least clear instructions.
- [ ] Tests that strangers are refused over a relay, not just on loopback.

## Reporting a security problem

Please don't open a public issue. Private vulnerability reporting is
enabled on GitHub: open the repository's **Security** tab and choose
**Report a vulnerability**.
