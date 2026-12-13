//! Reaching a member daemon: by name, then TCP, then TLS pinning its key, then the first
//! exchange. Daemons use it to pass entries to each other, and clients to connect and join.

use std::fmt;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::code::JoinCode;
use crate::entry::{Address, Hash, SignedEntry};
use crate::key::{PublicKey, SecretKey};
use crate::tls::{self, JOIN_ALPN, MEMBER_ALPN};
use crate::wire::{self, Answer, JoinAnswer, JoinRequest, MAX_MESSAGE, Offer, Refusal};

pub type Stream = tokio_rustls::client::TlsStream<TcpStream>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialError {
    /// The name doesn't resolve, which means this device is on another tailnet, or on none.
    NoSuchHost(String),
    /// Nothing answered, or the connection dropped before the daemon said anything.
    Unreachable(String),
    /// The daemon answered and said no.
    Refused(Refusal),
    /// Anything else, like a daemon that proved another key.
    Failed(String),
}

impl fmt::Display for DialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DialError::NoSuchHost(host) => write!(f, "{host} isn't on this tailnet"),
            DialError::Unreachable(reason) | DialError::Failed(reason) => f.write_str(reason),
            DialError::Refused(refusal) => write!(f, "{refusal}"),
        }
    }
}

impl std::error::Error for DialError {}

/// Connects to the daemon at `address`, which has to prove `daemon`.
pub async fn dial(
    address: &Address,
    key: &SecretKey,
    daemon: PublicKey,
    alpn: &[u8],
) -> Result<Stream, DialError> {
    let resolved: Vec<_> = tokio::net::lookup_host((address.host.as_str(), address.port))
        .await
        .map_err(|_| DialError::NoSuchHost(address.host.clone()))?
        .collect();
    if resolved.is_empty() {
        return Err(DialError::NoSuchHost(address.host.clone()));
    }
    let mut last = None;
    let mut tcp = None;
    for addr in resolved {
        match TcpStream::connect(addr).await {
            Ok(stream) => {
                tcp = Some(stream);
                break;
            }
            Err(error) => last = Some(error),
        }
    }
    let tcp = tcp.ok_or_else(|| {
        DialError::Unreachable(format!(
            "couldn't reach the device: {}",
            last.map_or_else(|| "no address".to_owned(), |error| error.to_string())
        ))
    })?;
    // Streaming text goes out a token at a time, which shouldn't wait to fill a packet.
    let _ = tcp.set_nodelay(true);
    tls::connect(key, daemon, alpn, tcp).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidData {
            DialError::Failed(error.to_string())
        } else {
            DialError::Unreachable(format!("the connection dropped: {error}"))
        }
    })
}

/// Connects as a member and swaps entries. Returns the stream, ready for the websocket
/// protocol unless the offer was only to sync, and the entries the daemon had that the
/// offer lacked.
pub async fn open_member(
    address: &Address,
    key: &SecretKey,
    daemon: PublicKey,
    offer: &Offer,
) -> Result<(Stream, Vec<SignedEntry>), DialError> {
    let mut stream = dial(address, key, daemon, MEMBER_ALPN).await?;
    let dropped =
        |error: std::io::Error| DialError::Unreachable(format!("the connection dropped: {error}"));
    wire::write(&mut stream, offer).await.map_err(dropped)?;
    match wire::read(&mut stream, MAX_MESSAGE)
        .await
        .map_err(dropped)?
    {
        Answer::Welcome { entries } => Ok((stream, entries)),
        Answer::Refused { refusal } => Err(DialError::Refused(refusal)),
    }
}

/// A join that waits for someone in the net to type `digits`. Dropping it stops waiting, and
/// the daemon takes the device off its list.
pub struct PendingJoin {
    pub digits: String,
    /// The member daemon's machine.
    pub name: String,
    stream: Stream,
}

impl fmt::Debug for PendingJoin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingJoin")
            .field("digits", &self.digits)
            .field("name", &self.name)
            .finish()
    }
}

/// A join request is a secret, a name and an address, so this is plenty.
const MAX_JOIN_ANSWER: usize = MAX_MESSAGE;

/// Asks the daemon that showed `code` to let `key` in, as `name`, with its own daemon at
/// `address` if it has one.
pub async fn start_join(
    code: &JoinCode,
    key: &SecretKey,
    name: &str,
    address: Option<Address>,
) -> Result<PendingJoin, DialError> {
    let mut stream = dial(&code.address, key, code.key, JOIN_ALPN).await?;
    let request = JoinRequest {
        secret: code.secret.clone(),
        name: name.to_owned(),
        address,
    };
    let dropped =
        |error: std::io::Error| DialError::Unreachable(format!("the connection dropped: {error}"));
    // A daemon with no code out refuses without reading, and may close before this is sent.
    let sent = wire::write(&mut stream, &request).await;
    let answer = wire::read(&mut stream, MAX_JOIN_ANSWER).await;
    match (answer, sent) {
        (Ok(JoinAnswer::Confirm { digits, name }), _) => Ok(PendingJoin {
            digits,
            name,
            stream,
        }),
        (Ok(JoinAnswer::Refused { refusal }), _) => Err(DialError::Refused(refusal)),
        (Ok(JoinAnswer::Joined { .. }), _) => Err(DialError::Failed(
            "the device answered out of order".to_owned(),
        )),
        (Err(error), _) => Err(dropped(error)),
    }
}

/// Waits for the digits to be typed. Returns the net's ID and entries.
pub async fn finish_join(mut pending: PendingJoin) -> Result<(Hash, Vec<SignedEntry>), DialError> {
    let answer = wire::read(&mut pending.stream, MAX_JOIN_ANSWER).await;
    let _ = pending.stream.shutdown().await;
    match answer {
        Ok(JoinAnswer::Joined { net, entries }) => Ok((net, entries)),
        Ok(JoinAnswer::Refused { refusal }) => Err(DialError::Refused(refusal)),
        Ok(JoinAnswer::Confirm { .. }) => Err(DialError::Failed(
            "the device answered out of order".to_owned(),
        )),
        Err(error) => Err(DialError::Unreachable(format!(
            "the device stopped answering: {error}"
        ))),
    }
}

/// Whether the other side has closed, for a daemon waiting on a join. Reading anything else
/// counts as closing too, because the device has nothing more to say.
pub async fn closed(stream: &mut (impl tokio::io::AsyncRead + Unpin)) {
    let mut byte = [0];
    let _ = stream.read(&mut byte).await;
}
