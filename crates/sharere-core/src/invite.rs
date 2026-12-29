//! `sharere/invite/1`: pairing with someone who isn't on your network.
//!
//! Pairing normally only works on the same network (see `gate`): strangers
//! on the internet are refused before they can say anything. An invite is
//! a one-time exception that the user makes on purpose:
//!
//! 1. The inviter creates an invite: its device ID, a random 128-bit secret
//!    and (if known) its relay, written as one line of text. The user sends
//!    it to the other person in a message.
//! 2. While it is open (at most [`VALID_FOR`]), strangers may connect to the
//!    inviter, but only to present a secret on this protocol.
//! 3. The joiner connects to the device ID in the invite (the connection
//!    proves that it reached that device) and presents the secret.
//! 4. A correct secret closes the invite (it works once) and admits that
//!    one device, for [`ADMIT_FOR`], to the normal pairing (`pairing`):
//!    both screens show the 6-digit code, the two people compare it over a
//!    call or message, and both confirm.
//!
//! [`MAX_FAILURES`] wrong secrets close the invite. Nothing is saved: an
//! invite doesn't survive a restart.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use data_encoding::BASE32_NOPAD;
use iroh::{
    endpoint::{ConnectError, ConnectingError, Connection, ConnectionError, TransportErrorCode},
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr, EndpointId, RelayUrl, TransportAddr,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::{events::Event, proto::close, shared::Shared, wire};

pub const ALPN: &[u8] = b"sharere/invite/1";
/// How long an invite can be used.
pub const VALID_FOR: Duration = Duration::from_secs(10 * 60);
/// How long a device that presented the right secret may take to pair.
pub const ADMIT_FOR: Duration = Duration::from_secs(5 * 60);
/// Devices that may be presenting a secret at once.
const MAX_JOINING: usize = 64;
/// How long a device may take to present its secret once connected.
const PRESENT_TIMEOUT: Duration = Duration::from_secs(5);
/// Wrong secrets before the invite is closed.
pub const MAX_FAILURES: u32 = 5;
/// What every invite starts with, so it's recognisable in a chat.
const PREFIX: &str = "sharere-invite-";
const SECRET_LEN: usize = 16;
const ID_LEN: usize = 32;
/// Relay URLs are short; anything longer isn't one of ours.
const MAX_RELAY_LEN: usize = 200;
/// Invite messages are tiny.
const MAX_MSG: usize = 256;
const STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// What a user sends to the person they invite.
#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    pub id: EndpointId,
    secret: [u8; SECRET_LEN],
    pub relay: Option<RelayUrl>,
}

// The secret stays out of logs.
impl std::fmt::Debug for Invite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invite").field("id", &self.id).field("relay", &self.relay).finish_non_exhaustive()
    }
}

impl Invite {
    /// One line of text: [`PREFIX`] and base32 of the ID, the secret and the
    /// relay URL.
    pub fn encode(&self) -> String {
        let mut b = Vec::with_capacity(ID_LEN + SECRET_LEN + 64);
        b.extend_from_slice(self.id.as_bytes());
        b.extend_from_slice(&self.secret);
        if let Some(r) = &self.relay {
            b.extend_from_slice(r.to_string().as_bytes());
        }
        format!("{PREFIX}{}", BASE32_NOPAD.encode(&b).to_ascii_lowercase())
    }

    /// Reads an invite as pasted: spaces, line breaks and letter case (chat
    /// apps change them) don't matter.
    pub fn parse(text: &str) -> Result<Invite> {
        const NOT_AN_INVITE: &str = "that isn't a Sharere invite: copy the whole code you were sent";
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        let body = compact.strip_prefix(PREFIX).ok_or_else(|| anyhow!(NOT_AN_INVITE))?;
        let bytes = BASE32_NOPAD.decode(body.to_ascii_uppercase().as_bytes()).map_err(|_| anyhow!(NOT_AN_INVITE))?;
        if bytes.len() < ID_LEN + SECRET_LEN || bytes.len() > ID_LEN + SECRET_LEN + MAX_RELAY_LEN {
            bail!(NOT_AN_INVITE);
        }
        let id = EndpointId::from_bytes(bytes[..ID_LEN].try_into().expect("32 bytes")).context(NOT_AN_INVITE)?;
        let secret = bytes[ID_LEN..ID_LEN + SECRET_LEN].try_into().expect("16 bytes");
        let rest = &bytes[ID_LEN + SECRET_LEN..];
        let relay = if rest.is_empty() {
            None
        } else {
            let url = std::str::from_utf8(rest).ok().and_then(|s| s.parse::<RelayUrl>().ok());
            Some(url.ok_or_else(|| anyhow!(NOT_AN_INVITE))?)
        };
        Ok(Invite { id, secret, relay })
    }

    /// Where to reach the inviting device.
    pub fn addr(&self) -> EndpointAddr {
        EndpointAddr::from_parts(self.id, self.relay.iter().cloned().map(TransportAddr::Relay))
    }
}

/// The open invite of this device (at most one), and the devices admitted
/// to pairing with it.
#[derive(Debug)]
pub struct Invites {
    open: Mutex<Option<Open>>,
    admitted: Mutex<HashMap<EndpointId, Instant>>,
    /// Devices presenting a secret right now. Separate from the slots for
    /// hellos, so they can't keep out devices on this network.
    slots: Arc<Semaphore>,
}

impl Default for Invites {
    fn default() -> Self {
        Self { open: Default::default(), admitted: Default::default(), slots: Arc::new(Semaphore::new(MAX_JOINING)) }
    }
}

struct Open {
    /// Compared as blake3 hashes: their equality check takes the same time
    /// whatever the input, so timing doesn't reveal the secret.
    secret: blake3::Hash,
    /// The invite itself, to show it again in a reopened window.
    text: String,
    expires: Instant,
    failures: u32,
}

// The secret stays out of logs.
impl std::fmt::Debug for Open {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Open").field("expires", &self.expires).finish_non_exhaustive()
    }
}

/// Why a secret was refused (said to the joiner).
const INVALID: &str = "this invite is no longer valid: ask for a new one";

impl Invites {
    /// Makes a new invite for this device, replacing any open one.
    pub fn create(&self, id: EndpointId, relay: Option<RelayUrl>) -> Invite {
        let secret: [u8; SECRET_LEN] = rand::random();
        let invite = Invite { id, secret, relay };
        *self.open.lock().unwrap() = Some(Open {
            secret: blake3::hash(&secret),
            text: invite.encode(),
            expires: Instant::now() + VALID_FOR,
            failures: 0,
        });
        invite
    }

    pub fn cancel(&self) {
        *self.open.lock().unwrap() = None;
    }

    /// Whether an invite can be used right now.
    pub fn is_open(&self) -> bool {
        self.is_open_at(Instant::now())
    }

    fn is_open_at(&self, now: Instant) -> bool {
        self.open.lock().unwrap().as_ref().is_some_and(|o| now < o.expires)
    }

    /// Whether `id` presented a valid secret and may pair now.
    pub fn admitted(&self, id: &EndpointId) -> bool {
        self.admitted_at(id, Instant::now())
    }

    fn admitted_at(&self, id: &EndpointId, now: Instant) -> bool {
        self.admitted.lock().unwrap().get(id).is_some_and(|until| now < *until)
    }

    /// Uses up `id`'s admission; whether it had one. Removed as its pairing
    /// starts, so several connections at once still get one attempt.
    pub fn take(&self, id: &EndpointId) -> bool {
        self.admitted.lock().unwrap().remove(id).is_some_and(|until| Instant::now() < until)
    }

    /// The text of the open invite and how long it still works.
    pub fn current(&self) -> Option<(String, Duration)> {
        let open = self.open.lock().unwrap();
        let o = open.as_ref()?;
        let left = o.expires.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        Some((o.text.clone(), left))
    }

    /// Whether someone may still use an invite or start pairing with it: a
    /// restart would lose that.
    pub fn in_use(&self) -> bool {
        let now = Instant::now();
        self.is_open_at(now) || self.admitted.lock().unwrap().values().any(|until| now < *until)
    }

    /// Checks a secret from `peer`. The right one closes the invite and
    /// admits `peer`; wrong ones count towards [`MAX_FAILURES`].
    fn redeem(&self, peer: EndpointId, secret: &[u8], now: Instant) -> Result<(), &'static str> {
        let mut open = self.open.lock().unwrap();
        let Some(o) = open.as_mut().filter(|o| now < o.expires) else {
            *open = None;
            return Err(INVALID);
        };
        if blake3::hash(secret) == o.secret {
            *open = None;
            let mut admitted = self.admitted.lock().unwrap();
            admitted.retain(|_, until| now < *until);
            admitted.insert(peer, now + ADMIT_FOR);
            Ok(())
        } else {
            o.failures += 1;
            if o.failures >= MAX_FAILURES {
                tracing::warn!("invite closed after {MAX_FAILURES} wrong codes");
                *open = None;
            }
            Err(INVALID)
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum Msg {
    Join { secret: Vec<u8> },
    Reply { ok: bool, reason: String },
}

/// Presents `invite`'s secret to the device that made it. Ok means that
/// device now accepts pairing from this one.
pub async fn join(endpoint: &Endpoint, invite: &Invite) -> Result<()> {
    let conn = match wire::connect(endpoint, invite.addr(), ALPN).await {
        Ok(c) => c,
        // Without an open invite the other device refuses us at the door.
        Err(e) if refused(&e) => bail!(INVALID),
        Err(e) => {
            return Err(e.context(
                "couldn't reach the device that made this invite: it must be on, with Sharere open and \
                 \"Send over the internet\" on",
            ))
        }
    };
    let asked = tokio::time::timeout(STEP_TIMEOUT, async {
        let (mut send, mut recv) = conn.open_bi().await?;
        wire::write_frame(&mut send, &Msg::Join { secret: invite.secret.to_vec() }).await?;
        wire::expect_frame_max::<Msg>(&mut recv, MAX_MSG).await
    })
    .await;
    // The same refusal, but after the handshake (a direct connection).
    let turned_away = matches!(conn.close_reason(),
        Some(ConnectionError::ApplicationClosed(c)) if c.error_code == close::NOT_PAIRED.into());
    conn.close(0u32.into(), b"bye");
    let reply = match asked {
        Ok(Ok(r)) => r,
        _ if turned_away => bail!(INVALID),
        Ok(Err(e)) => return Err(e),
        Err(_) => bail!("the other device didn't answer"),
    };
    if conn.remote_id() != invite.id {
        bail!("connected to the wrong device");
    }
    match reply {
        Msg::Reply { ok: true, .. } => Ok(()),
        Msg::Reply { ok: false, reason } => Err(anyhow!(crate::hello::clean_name(&reason))),
        Msg::Join { .. } => bail!("unexpected invite message"),
    }
}

/// Whether the other device refused the connection before the handshake.
fn refused(e: &anyhow::Error) -> bool {
    let closed = match e.downcast_ref::<ConnectError>() {
        Some(ConnectError::Connecting { source: ConnectingError::ConnectionError { source, .. }, .. }) => source,
        Some(ConnectError::Connection { source, .. }) => source,
        _ => return false,
    };
    matches!(closed, ConnectionError::ConnectionClosed(c) if c.error_code == TransportErrorCode::CONNECTION_REFUSED)
}

#[derive(Clone)]
pub struct InviteHandler {
    pub invites: Arc<Invites>,
    pub shared: Arc<Shared>,
}

impl std::fmt::Debug for InviteHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InviteHandler")
    }
}

impl ProtocolHandler for InviteHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let Ok(_slot) = self.invites.slots.clone().try_acquire_owned() else {
            conn.close(0u32.into(), b"busy");
            return Ok(());
        };
        if let Err(e) = self.answer(&conn).await {
            tracing::debug!("invite ended: {e:#}");
        }
        conn.close(0u32.into(), b"bye");
        Ok(())
    }
}

impl InviteHandler {
    async fn answer(&self, conn: &Connection) -> Result<()> {
        let peer = conn.remote_id();
        let (mut send, msg) = tokio::time::timeout(PRESENT_TIMEOUT, async {
            let (send, mut recv) = conn.accept_bi().await?;
            anyhow::Ok((send, wire::expect_frame_max::<Msg>(&mut recv, MAX_MSG).await?))
        })
        .await??;
        let Msg::Join { secret } = msg else { bail!("unexpected invite message") };
        // A device that is still paired here may join too: its side may have
        // removed this one, and then pairing again is what puts it right.
        let result = self.invites.redeem(peer, &secret, Instant::now());
        let ok = result.is_ok();
        let reason = result.err().unwrap_or_default().to_string();
        if ok {
            tracing::info!(%peer, "invite used");
            self.shared.emit(Event::InviteUsed { peer });
        }
        // Time-limited, or a peer that doesn't read could keep its slot.
        tokio::time::timeout(PRESENT_TIMEOUT, wire::write_frame(&mut send, &Msg::Reply { ok, reason })).await??;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> EndpointId {
        iroh::SecretKey::generate().public()
    }

    #[test]
    fn invites_survive_chat_apps() {
        let relay: RelayUrl = "https://euc1-1.relay.n0.iroh.link./".parse().unwrap();
        for relay in [None, Some(relay)] {
            let inv = Invites::default().create(id(), relay);
            let text = inv.encode();
            assert!(text.starts_with(PREFIX) && !text.contains(' '), "{text}");
            assert_eq!(Invite::parse(&text).unwrap(), inv);
            // Wrapped, upper-cased and padded with spaces by a chat app.
            let (head, tail) = text.split_at(30);
            let mangled = format!("  {}\n{} ", head.to_uppercase(), tail);
            assert_eq!(Invite::parse(&mangled).unwrap(), inv);
        }
    }

    #[test]
    fn other_text_is_not_an_invite() {
        let good = Invites::default().create(id(), None).encode();
        for bad in ["", "hello", PREFIX, &good[..good.len() - 10], &format!("{good}xx"), "sharere-invite-!!!!"] {
            assert!(Invite::parse(bad).is_err(), "{bad:?}");
        }
        // The secret is never printed.
        let inv = Invite::parse(&good).unwrap();
        assert!(!format!("{inv:?}").contains(&format!("{:?}", inv.secret)));
    }

    #[test]
    fn an_invite_works_once_and_admits_only_its_user() {
        let invites = Invites::default();
        let inv = invites.create(id(), None);
        let (joiner, other) = (id(), id());
        let now = Instant::now();
        assert!(invites.is_open_at(now));
        assert!(!invites.admitted_at(&joiner, now));
        assert!(invites.redeem(joiner, &inv.secret, now).is_ok());
        assert!(invites.admitted_at(&joiner, now) && !invites.admitted_at(&other, now));
        assert!(!invites.is_open_at(now), "used up");
        assert!(invites.redeem(other, &inv.secret, now).is_err(), "a second use");
        assert!(!invites.admitted_at(&joiner, now + ADMIT_FOR), "pairing has to start soon");
        assert!(invites.in_use(), "a restart would lose the admission");
        assert!(invites.take(&joiner), "its one attempt");
        assert!(!invites.take(&joiner) && !invites.admitted_at(&joiner, now), "no second one");
        assert!(!invites.in_use());
    }

    #[test]
    fn wrong_codes_and_time_close_the_invite() {
        let invites = Invites::default();
        let inv = invites.create(id(), None);
        let now = Instant::now();
        for _ in 0..MAX_FAILURES - 1 {
            assert!(invites.redeem(id(), b"guess", now).is_err());
        }
        assert!(invites.is_open_at(now), "a few typos are fine");
        assert!(invites.redeem(id(), b"guess", now).is_err());
        assert!(!invites.is_open_at(now), "too many wrong codes");
        assert!(invites.redeem(id(), &inv.secret, now).is_err(), "even the right one now");

        let inv = invites.create(id(), None);
        let later = Instant::now() + VALID_FOR;
        assert!(!invites.is_open_at(later), "expired");
        assert!(invites.redeem(id(), &inv.secret, later).is_err());
        let inv = invites.create(id(), None);
        invites.cancel();
        assert!(invites.redeem(id(), &inv.secret, Instant::now()).is_err(), "cancelled");
    }

    #[test]
    fn a_new_invite_replaces_the_old_one() {
        let invites = Invites::default();
        let old = invites.create(id(), None);
        let new = invites.create(id(), None);
        let (text, left) = invites.current().unwrap();
        assert_eq!(text, new.encode(), "a reopened window shows the one that works");
        assert!(left <= VALID_FOR && left > VALID_FOR / 2);
        let now = Instant::now();
        assert!(invites.redeem(id(), &old.secret, now).is_err());
        assert!(invites.redeem(id(), &new.secret, now).is_ok());
        assert!(invites.current().is_none());
    }
}
