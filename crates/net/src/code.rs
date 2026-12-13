//! The code a member daemon shows to let a new device join, as text and as a QR code.

use std::fmt;

use crate::entry::Address;
use crate::key::PublicKey;

/// Where the daemon listens, which key it proves there, and a secret that only works for a
/// few minutes. The secret only lets a device ask: someone in the net still types the
/// digits that device shows.
///
/// As text it's `tectr:<host>:<port>:<key>:<secret>`. Colons can't appear in a DNS name, a
/// hex key or the secret, so each part ends where the next colon is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinCode {
    pub address: Address,
    pub key: PublicKey,
    pub secret: String,
}

const PREFIX: &str = "tectr:";

impl JoinCode {
    /// Accepts the code with whatever space copying it added around it.
    pub fn parse(text: &str) -> Option<Self> {
        let rest = text.trim().strip_prefix(PREFIX)?;
        let mut parts = rest.split(':');
        let (host, port, key, secret) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let host_ok = !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
        let secret_ok = !secret.is_empty() && secret.chars().all(|c| c.is_ascii_alphanumeric());
        if !host_ok || !secret_ok {
            return None;
        }
        Some(Self {
            address: Address {
                host: host.to_owned(),
                port: port.parse().ok()?,
            },
            key: key.parse().ok()?,
            secret: secret.to_owned(),
        })
    }
}

impl fmt::Display for JoinCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{PREFIX}{}:{}:{}:{}",
            self.address.host, self.address.port, self.key, self.secret
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::SecretKey;

    #[test]
    fn a_code_survives_being_copied() {
        let code = JoinCode {
            address: Address {
                host: "my-dev-box.tail-12ab.ts.net".to_owned(),
                port: 7768,
            },
            key: SecretKey::generate().public(),
            secret: "0123456789abcdef0123456789abcdef".to_owned(),
        };
        let text = code.to_string();
        assert_eq!(JoinCode::parse(&format!("  {text}\n")), Some(code.clone()));
        for broken in [
            "",
            "tectr:",
            &text.replace("tectr:", "other:"),
            &format!("{text}:extra"),
            &text.replace(":7768:", ":port:"),
            &text.replace(&code.secret, ""),
            &text.replace(&code.key.to_string(), "abc"),
            &text.replace("my-dev-box", "my dev box"),
        ] {
            assert_eq!(JoinCode::parse(broken), None, "{broken:?}");
        }
    }
}
