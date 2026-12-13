//! What members and joining devices say over TLS before anything else. Each message is a
//! 4 byte big endian length and then JSON.
//!
//! A member's connection, over [`crate::MEMBER_ALPN`]: the client sends an [`Offer`] with
//! every entry it holds for the net, and the daemon answers with an [`Answer`]. A welcome
//! carries the entries the client lacked, and then the websocket protocol starts, unless
//! the client only came to sync.
//!
//! A join, over [`crate::JOIN_ALPN`]: the device sends a [`JoinRequest`], and the daemon
//! answers with [`JoinAnswer::Confirm`] and later the outcome, or only a refusal. A daemon
//! with no code out refuses without reading anything.

use std::io;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::entry::{Address, Hash, SignedEntry};
use crate::members::MAX_ENTRIES;

/// Room for every entry a net may have, with plenty to spare.
pub const MAX_MESSAGE: usize = MAX_ENTRIES * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub net: Hash,
    pub entries: Vec<SignedEntry>,
    /// A daemon passing entries on, which closes once it has the answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sync_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Answer {
    Welcome { entries: Vec<SignedEntry> },
    Refused { refusal: Refusal },
}

/// Why a daemon closed, said before it closes because TCP carries no reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Refusal {
    #[error("this device isn't a member of the net")]
    NotMember,
    #[error("the device is in another net")]
    OtherNet,
    /// The machine is only briefly awake, as a sleeping Mac is every so often.
    #[error("the device is asleep")]
    Asleep,
    #[error("the device isn't adding anyone right now")]
    NotJoining,
    #[error("{message}")]
    Other { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequest {
    pub secret: String,
    /// What the net lists the device as, such as its machine's name.
    pub name: String,
    /// Where the device's daemon listens, for a device with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum JoinAnswer {
    /// The secret was right, and the device waits for someone in the net to type `digits`,
    /// which it shows. They're picked for this device, so seeing the code isn't enough.
    Confirm {
        digits: String,
        /// The daemon's machine.
        name: String,
    },
    /// The device is a member, and these are the net's entries.
    Joined {
        net: Hash,
        entries: Vec<SignedEntry>,
    },
    Refused {
        refusal: Refusal,
    },
}

pub async fn write<T: Serialize>(
    stream: &mut (impl AsyncWrite + Unpin),
    message: &T,
) -> io::Result<()> {
    let json = serde_json::to_vec(message).map_err(io::Error::other)?;
    let len = u32::try_from(json.len()).map_err(io::Error::other)?;
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&json).await?;
    stream.flush().await
}

/// Reads one message, refusing one longer than `max` before reading it.
pub async fn read<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
    max: usize,
) -> io::Result<T> {
    let mut len = [0; 4];
    stream.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the message is too long",
        ));
    }
    let mut json = vec![0; len];
    stream.read_exact(&mut json).await?;
    serde_json::from_slice(&json).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_arrive_whole_and_long_ones_are_refused() {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        let refused = Answer::Refused {
            refusal: Refusal::Asleep,
        };
        write(&mut a, &refused).await.unwrap();
        let read_back: Answer = read(&mut b, 1024).await.unwrap();
        assert_eq!(read_back, refused);

        write(&mut a, &"x".repeat(2000)).await.unwrap();
        let error = read::<String>(&mut b, 1024).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
