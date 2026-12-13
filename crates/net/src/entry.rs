//! One signed change to a net's member list, and the bytes it's signed as.
//!
//! An entry is kept and sent as the exact bytes that were signed, so nothing is ever
//! serialized again before checking a signature. The format is a version byte, then each
//! field in a fixed order: keys and hashes as their 32 bytes, numbers big endian, text as a
//! 2 byte length and UTF-8, and an optional field as a 0 or 1 byte before it. Decoding
//! refuses anything left over, so every entry has one encoding.

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::key::{InvalidKey, PublicKey, SIGNATURE_LEN, SecretKey, hex, unhex};

const VERSION: u8 = 1;
/// Signatures cover this and then the entry, so no other signed message can pass for one.
const SIGNING_CONTEXT: &[u8] = b"tectr net entry\0";
/// Longer than any name a person gives a device, or any DNS name.
pub const MAX_TEXT: usize = 512;
/// An entry names the newest entries its signer knew. More than this many at once means
/// something is wrong, and it keeps an entry small.
pub const MAX_PARENTS: usize = 64;

/// The SHA-256 of an entry's bytes. A net's ID is the hash of its `created` entry.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    pub fn of(bytes: &[u8]) -> Self {
        let mut hash = [0; 32];
        hash.copy_from_slice(digest(&SHA256, bytes).as_ref());
        Self(hash)
    }

    pub fn short(&self) -> String {
        self.to_string()[..8].to_owned()
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex(&self.0))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({})", self.short())
    }
}

impl FromStr for Hash {
    type Err = InvalidKey;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        unhex(text).map(Self).ok_or(InvalidKey)
    }
}

impl Serialize for Hash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Hash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Where a member's daemon listens: its full Tailscale name, like `devbox.tail1234.ts.net`,
/// and a port. Tests use a loopback address.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.host, self.port)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Starts a net. Its signer is the first member, a daemon.
    Created {
        /// The tailnet's MagicDNS domain, like `tail1234.ts.net`.
        domain: String,
        name: String,
        address: Address,
    },
    Added {
        key: PublicKey,
        name: String,
        /// Only for a device with a daemon.
        address: Option<Address>,
        /// The member whose client typed the digits the new device showed.
        approved_by: PublicKey,
    },
    Removed {
        key: PublicKey,
    },
    /// The signer's daemon listens somewhere else now. Only a device can move itself.
    Moved {
        address: Address,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The net's ID. A `created` entry has none, because its hash is the ID.
    pub net: Option<Hash>,
    pub signer: PublicKey,
    /// The entry that made the signer a member. None only for `created`.
    pub by: Option<Hash>,
    /// The newest entries the signer knew, so a removal says what the removed member had
    /// done before it.
    pub parents: Vec<Hash>,
    /// On the signer's clock. Only used to pick the newest of a member's addresses.
    pub at_ms: i64,
    pub change: Change,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EntryError {
    #[error("the entry is damaged")]
    Damaged,
    #[error("the entry's signature doesn't check out")]
    BadSignature,
    #[error("the entry is too large")]
    TooLarge,
}

impl Entry {
    pub fn encode(&self) -> Result<Vec<u8>, EntryError> {
        let mut out = Writer::default();
        out.u8(VERSION);
        let kind = match self.change {
            Change::Created { .. } => 0,
            Change::Added { .. } => 1,
            Change::Removed { .. } => 2,
            Change::Moved { .. } => 3,
        };
        out.u8(kind);
        out.option(self.net.as_ref(), |out, net| out.bytes(&net.0));
        out.bytes(&self.signer.0);
        out.option(self.by.as_ref(), |out, by| out.bytes(&by.0));
        if self.parents.len() > MAX_PARENTS {
            return Err(EntryError::TooLarge);
        }
        out.u8(self.parents.len() as u8);
        for parent in &self.parents {
            out.bytes(&parent.0);
        }
        out.bytes(&self.at_ms.to_be_bytes());
        match &self.change {
            Change::Created {
                domain,
                name,
                address,
            } => {
                out.text(domain)?;
                out.text(name)?;
                out.address(address)?;
            }
            Change::Added {
                key,
                name,
                address,
                approved_by,
            } => {
                out.bytes(&key.0);
                out.text(name)?;
                out.u8(u8::from(address.is_some()));
                if let Some(address) = address {
                    out.address(address)?;
                }
                out.bytes(&approved_by.0);
            }
            Change::Removed { key } => out.bytes(&key.0),
            Change::Moved { address } => out.address(address)?,
        }
        Ok(out.0)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, EntryError> {
        let mut input = Reader(bytes);
        if input.u8()? != VERSION {
            return Err(EntryError::Damaged);
        }
        let kind = input.u8()?;
        let net = input.option(|input| input.array().map(Hash))?;
        let signer = PublicKey(input.array()?);
        let by = input.option(|input| input.array().map(Hash))?;
        let count = input.u8()? as usize;
        if count > MAX_PARENTS {
            return Err(EntryError::TooLarge);
        }
        let parents = (0..count)
            .map(|_| input.array().map(Hash))
            .collect::<Result<_, _>>()?;
        let at_ms = i64::from_be_bytes(input.array()?);
        let change = match kind {
            0 => Change::Created {
                domain: input.text()?,
                name: input.text()?,
                address: input.address()?,
            },
            1 => Change::Added {
                key: PublicKey(input.array()?),
                name: input.text()?,
                address: input.option(Reader::address)?,
                approved_by: PublicKey(input.array()?),
            },
            2 => Change::Removed {
                key: PublicKey(input.array()?),
            },
            3 => Change::Moved {
                address: input.address()?,
            },
            _ => return Err(EntryError::Damaged),
        };
        if !input.0.is_empty() {
            return Err(EntryError::Damaged);
        }
        // Only `created` starts a net, so only it goes without one.
        let created = matches!(change, Change::Created { .. });
        if created != net.is_none() || created != by.is_none() {
            return Err(EntryError::Damaged);
        }
        Ok(Self {
            net,
            signer,
            by,
            parents,
            at_ms,
            change,
        })
    }

    /// Signs the entry. `key` has to be the signer's.
    pub fn sign(&self, key: &SecretKey) -> Result<SignedEntry, EntryError> {
        assert_eq!(
            self.signer,
            key.public(),
            "an entry is signed by its signer"
        );
        let bytes = self.encode()?;
        let signature = key.sign(&signing_message(&bytes));
        Ok(SignedEntry { bytes, signature })
    }
}

fn signing_message(bytes: &[u8]) -> Vec<u8> {
    [SIGNING_CONTEXT, bytes].concat()
}

/// An entry as it was signed. It travels and is stored as one base64 string.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedEntry {
    bytes: Vec<u8>,
    signature: [u8; SIGNATURE_LEN],
}

impl SignedEntry {
    pub fn hash(&self) -> Hash {
        Hash::of(&self.bytes)
    }

    /// Decodes the entry and checks that its signer signed it.
    pub fn open(&self) -> Result<Entry, EntryError> {
        let entry = Entry::decode(&self.bytes)?;
        if !entry
            .signer
            .verify(&signing_message(&self.bytes), &self.signature)
        {
            return Err(EntryError::BadSignature);
        }
        Ok(entry)
    }
}

impl fmt::Debug for SignedEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SignedEntry({})", self.hash().short())
    }
}

impl fmt::Display for SignedEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&URL_SAFE_NO_PAD.encode([&self.bytes[..], &self.signature].concat()))
    }
}

impl FromStr for SignedEntry {
    type Err = EntryError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bytes = URL_SAFE_NO_PAD
            .decode(text.trim())
            .map_err(|_| EntryError::Damaged)?;
        if bytes.len() <= SIGNATURE_LEN {
            return Err(EntryError::Damaged);
        }
        if bytes.len() > 64 * 1024 {
            return Err(EntryError::TooLarge);
        }
        let (bytes, signature) = bytes.split_at(bytes.len() - SIGNATURE_LEN);
        Ok(Self {
            bytes: bytes.to_vec(),
            signature: signature.try_into().map_err(|_| EntryError::Damaged)?,
        })
    }
}

impl Serialize for SignedEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SignedEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn text(&mut self, text: &str) -> Result<(), EntryError> {
        if text.len() > MAX_TEXT {
            return Err(EntryError::TooLarge);
        }
        self.bytes(&(text.len() as u16).to_be_bytes());
        self.bytes(text.as_bytes());
        Ok(())
    }

    fn address(&mut self, address: &Address) -> Result<(), EntryError> {
        self.text(&address.host)?;
        self.bytes(&address.port.to_be_bytes());
        Ok(())
    }

    fn option<T>(&mut self, value: Option<&T>, write: impl FnOnce(&mut Self, &T)) {
        match value {
            None => self.u8(0),
            Some(value) => {
                self.u8(1);
                write(self, value);
            }
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8], EntryError> {
        if self.0.len() < len {
            return Err(EntryError::Damaged);
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8, EntryError> {
        Ok(self.take(1)?[0])
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], EntryError> {
        self.take(N)?.try_into().map_err(|_| EntryError::Damaged)
    }

    fn text(&mut self) -> Result<String, EntryError> {
        let len = u16::from_be_bytes(self.array()?) as usize;
        if len > MAX_TEXT {
            return Err(EntryError::TooLarge);
        }
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| EntryError::Damaged)
    }

    fn address(&mut self) -> Result<Address, EntryError> {
        Ok(Address {
            host: self.text()?,
            port: u16::from_be_bytes(self.array()?),
        })
    }

    fn option<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, EntryError>,
    ) -> Result<Option<T>, EntryError> {
        match self.u8()? {
            0 => Ok(None),
            1 => read(self).map(Some),
            _ => Err(EntryError::Damaged),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address() -> Address {
        Address {
            host: "devbox.tail1234.ts.net".to_owned(),
            port: 7768,
        }
    }

    #[test]
    fn an_entry_reads_back_as_it_was_signed() {
        let key = SecretKey::generate();
        let created = Entry {
            net: None,
            signer: key.public(),
            by: None,
            parents: vec![],
            at_ms: 1,
            change: Change::Created {
                domain: "tail1234.ts.net".to_owned(),
                name: "devbox".to_owned(),
                address: address(),
            },
        };
        let signed = created.sign(&key).unwrap();
        assert_eq!(signed.open().unwrap(), created);
        let text = signed.to_string();
        assert_eq!(text.parse::<SignedEntry>().unwrap(), signed);

        let added = Entry {
            net: Some(signed.hash()),
            signer: key.public(),
            by: Some(signed.hash()),
            parents: vec![signed.hash()],
            at_ms: -5,
            change: Change::Added {
                key: SecretKey::generate().public(),
                name: "Phone \u{1f4f1}".to_owned(),
                address: None,
                approved_by: key.public(),
            },
        };
        let signed = added.sign(&key).unwrap();
        assert_eq!(signed.open().unwrap(), added);
    }

    #[test]
    fn a_changed_byte_or_another_signer_is_caught() {
        let key = SecretKey::generate();
        let entry = Entry {
            net: Some(Hash([7; 32])),
            signer: key.public(),
            by: Some(Hash([7; 32])),
            parents: vec![Hash([7; 32])],
            at_ms: 3,
            change: Change::Removed {
                key: SecretKey::generate().public(),
            },
        };
        let signed = entry.sign(&key).unwrap();
        let mut bytes = signed.bytes.clone();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let tampered = SignedEntry {
            bytes,
            signature: signed.signature,
        };
        assert_eq!(tampered.open(), Err(EntryError::BadSignature));

        let mut longer = signed.bytes.clone();
        longer.push(0);
        assert_eq!(Entry::decode(&longer), Err(EntryError::Damaged));
        assert!("not an entry".parse::<SignedEntry>().is_err());
    }

    #[test]
    fn only_created_goes_without_a_net() {
        let key = SecretKey::generate();
        let entry = Entry {
            net: None,
            signer: key.public(),
            by: None,
            parents: vec![],
            at_ms: 0,
            change: Change::Removed { key: key.public() },
        };
        let bytes = entry.encode().unwrap();
        assert_eq!(Entry::decode(&bytes), Err(EntryError::Damaged));
    }
}
