//! tectr nets: devices that trust each other completely, inside one Tailscale tailnet.
//!
//! - [`members`]: the signed entries that say who's in a net, and how they fold into the
//!   member list. Pure code, with no I/O.
//! - [`tls`]: the mutual TLS stream members talk over, each side pinning the other's key.
//! - [`wire`]: what the two sides say on it before the websocket protocol starts.
//! - [`code`]: the code that lets a new device join.
//! - [`client`]: dialing a member daemon, as a member or to join.

pub mod client;
pub mod code;
pub mod entry;
pub mod key;
pub mod members;
pub mod tls;
pub mod wire;

pub use code::JoinCode;
pub use entry::{Address, Change, Entry, EntryError, Hash, SignedEntry};
pub use key::{PublicKey, SecretKey};
pub use members::{Member, Members, Net, NetError};
pub use tls::{JOIN_ALPN, MEMBER_ALPN};
