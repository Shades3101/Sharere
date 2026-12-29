# Security

How Sharere keeps your files safe, what it doesn't protect against yet, and
what sending over the internet exposes. This is for the owner and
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
| A stranger on the internet | Nothing, unless they know the device ID: then they can see which relay it uses (from n0's lookup server). Connecting is refused before the handshake when through a relay, and after it when direct. Can't say hello, pair or send. While you have an invite open (10 minutes at most), someone who knows the device ID can connect to present a code, and may learn this device's IP addresses. |
| Someone who gets hold of your invite | Try to pair, once, in those 10 minutes. You still have to confirm the 6-digit code, so compare it with the person you invited. |
| n0, which runs the public relays and lookup server | See device IDs, IP addresses, when devices are online, and which devices talk to which, and how much. Can't read or change files. |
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
installs a verified update once no transfer, invite or pairing is going on
(`update.rs:13-16`, `:47-84`). `scripts/publish-release.sh` signs the files
locally, so the key never goes to GitHub; the key's password is read from
the macOS Keychain, and a password file is only a fallback with a warning
(`publish-release.sh:26-45`).

**Visibility.** With "Visible" off, the device stops announcing itself on mDNS
(`crates/sharere-core/src/settings.rs:83`), answers hellos only from paired
devices (`hello.rs:161`), and refuses pairing (`pairing.rs:243-246`).

**Sending over the internet** ("Send over the internet", on by default;
`settings.json` `internet`, `crates/sharere-core/src/settings.rs`). Off: relays
are turned off and nothing is published, as in Phase 1
(`Internet::Off`, `node.rs:362`). On: see *Phase 2* below.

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

In place since the release after 0.6.0. Sharere uses iroh 1.6.0 (see
`Cargo.lock`). Claims below were checked against the iroh 1.6.0 source;
file names point there (`iroh-1.6.0/src/...`).

**What's public.** With the setting on, each device publishes one signed
record to n0's DNS server (pkarr), keyed by its device ID: its home relay
URL. Nothing else: no IP addresses (iroh's publisher only publishes relay
URLs by default, `address_lookup/pkarr.rs:166-171`, `:215-224`, and Sharere
also clears IPs itself), and not the info tag that mDNS carries
(`add_internet_lookup` and `PublishWithoutTag` in `node.rs`). Anyone who knows a device ID can
look up its relay, over and over, and so roughly where (which region's relay)
the device is and when it's online. The device ID never changes. Turn the
setting off to publish nothing.

**What relays see.** Relays forward encrypted QUIC packets; they can't read
or change them (TLS 1.3 between the devices). A relay sees both devices' IDs
(it routes by ID, and the connecting device proves its key to the relay;
`endpoint/connection.rs:62-71`: an incoming relay connection names the
remote ID), their IP addresses, when they connect, and how much they send.
Sharere uses n0's free public relays. n0 says they are rate-limited, with no
uptime promise, and "suitable for development and testing"
([iroh relays](https://docs.iroh.computer/concepts/relays)).

**What a peer learns.** Once a connection is up, iroh tells the other side
this device's direct addresses to try a direct path, *before* the app sees
the connection: "NAT traversal starts before this hook runs, so a remote that
a hook rejects may already have received this endpoint's direct addresses"
(`endpoint/hooks.rs:93-95`). So a stranger must be refused *before* the
handshake. Through a relay that is possible, because the relay names the
connecting device: Sharere refuses every unpaired device there
(`gate.rs:88-117`, installed at `node.rs:440`). A stranger who already knows
the device's public IP and port can start a direct handshake; it then learns
nothing new (it already had the address) and is refused after it.

**Who may connect** (`crates/sharere-core/src/gate.rs`):

- Through a relay: paired devices only; others are refused before the
  handshake. The exception is an open invite (below).
- From an internet address: must first prove the address (a QUIC retry),
  and is rate-limited: 20 attempts per address and 200 in total every 10
  seconds (`gate.rs:35-39`). Over the limit, packets are ignored.
- From this network (private, link-local or loopback addresses, or an
  address inside one of this computer's own networks, `is_local` in `netpath.rs`):
  as before.
- After the handshake: a device that isn't paired may only use hello and
  pairing, and only over this network (`gate.rs:119-121`, `:158-167`).
  Everything else is closed with "not paired". `PairedOnly` still checks
  the file and speed-test protocols too (`node.rs`, `PairedOnly`).
- At most 16 hellos from unpaired devices run at once (`hello.rs`,
  `gate.rs:42`).

**Pairing stays on the same network, unless you make an invite.** Without
one, strangers on the internet can't
reach pairing at all (above), so they can't spam pairing prompts, keep the
global pairing wait high, or hold the pairing lock. `Node::pair` also
refuses up front when the other device was last reached over the internet
(`node.rs:607-614`). A stranger on the same Wi-Fi can still do what the
table at the top says.

**Invites** (`crates/sharere-core/src/invite.rs`). To pair with someone on
another network, the user makes an invite and sends it to them. It holds
the device ID, the relay URL and a random 128-bit secret.

- While it is open, unpaired devices may connect from anywhere, but only to
  the invite protocol, which reads one message of at most 256 bytes: the
  secret, within 5 seconds. Through relays, 20 such connections are let in
  every 10 seconds, and 64 are handled at once (apart from hellos).
- The right secret closes the invite and lets that one device ID, for 5
  minutes, make one attempt at the normal pairing: commit/reveal, the
  6-digit code on both screens, and a yes from both users.
- It closes after one use, 10 minutes, 5 wrong secrets, a newer invite,
  **Cancel invite**, or a restart. It is kept in memory only (so a reopened
  window can show it again), and never logged.
- The joiner reaches exactly the device named in the invite: its ID is the
  key the connection is checked against. The 6-digit code protects the
  inviter: if someone else took the invite from the chat and used it first,
  the person invited sees no code, or a different one.
- The cost: while an invite is open, a stranger who already knows the
  device ID can finish a handshake through a relay, so iroh may tell it this
  device's IP addresses (see "What a peer learns"). They could also use up
  the 5 tries, or crowd out the person you invited by connecting over and
  over; you'd need a new invite.
- An invite works while **Visible to my devices** is off: making one is a
  request to be paired with.

**Tests.** `crates/sharere-core/tests/relay.rs` runs iroh's test relay in
the test process (no internet): two paired devices with direct connections
turned off send a file through it and report the relay path; a stranger on
the same relay can't say hello, pair or send. A second test checks that two
devices on the same network still connect directly with relays on. A third
pairs two devices that share only the relay with an invite, and checks that
no invite, a replaced one and a used one are all refused. Unit
tests in `gate.rs` and `netpath.rs` cover the limits and the address rules.

### Checklist

- [x] Hello and pairing closed to the internet by default. Done as "only on
      this network" in `gate.rs`, plus one-time invites the user makes.
- [x] A cap on incoming unpaired connections, in total and per IP: rate limits
      per IP and in total before the handshake (`gate.rs:35-84`), relay
      strangers refused outright, at most 16 unpaired hellos at once.
- [ ] Per-IP and per-ID pairing limits. Not needed for the internet now
      (internet strangers reach pairing only with an invite, once),
      but a stranger on the same Wi-Fi can still keep the global pairing wait
      high, as before.
- [x] Decide what's published and where: the relay URL only, on n0's DNS
      server (above). Owner's decision: free, no own server for now.
- [ ] Decide on relays: self-hosted or a paid plan. For now the owner chose
      n0's free public relays (no money). They are "for development and
      testing"; revisit if they get slow or unreliable.
- [x] Check what a relay and an unpaired peer learn, against the iroh 1.6
      code (above).
- [x] Per-device "ask first" and download marking shipped.
- [ ] A way to tell paired devices that a key is retired (for stolen
      laptops), or at least clear instructions. Still: forget the device on
      each of your other laptops.
- [x] Tests that strangers are refused over a relay, not just on loopback
      (`tests/relay.rs`).

## Reporting a security problem

Please don't open a public issue. Private vulnerability reporting is
enabled on GitHub: open the repository's **Security** tab and choose
**Report a vulnerability**.
