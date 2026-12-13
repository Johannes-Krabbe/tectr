//! What a client without a daemon of its own, like a phone, keeps on disk for each net it
//! joined: its key in that net and the net's entries. A client on a machine with a daemon
//! uses that daemon's net instead, and proves the daemon's key, which it reads from the
//! file [`machine_key_path`] names.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use net::{Hash, Net, SecretKey, SignedEntry};
use protocol::Channel;
use serde::{Deserialize, Serialize};

pub struct ClientStore {
    dir: PathBuf,
}

/// One net as it's kept.
#[derive(Serialize, Deserialize)]
struct Kept {
    net: Hash,
    key: String,
    entries: Vec<SignedEntry>,
}

impl ClientStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `<data dir>/<channel>/client`, next to the daemon's data, so dev builds never use
    /// the installed app's nets.
    pub fn default_dir() -> Option<PathBuf> {
        Some(
            dirs::data_dir()?
                .join(Channel::current().dir_name())
                .join("client"),
        )
    }

    fn path(&self) -> PathBuf {
        self.dir.join("nets.json")
    }

    /// The nets this client joined, with its key in each. One that doesn't read back is
    /// left out.
    pub fn nets(&self) -> Vec<(Net, SecretKey)> {
        let kept: Vec<Kept> = fs::read_to_string(self.path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        kept.into_iter()
            .filter_map(|kept| {
                let key = SecretKey::from_hex(&kept.key).ok()?;
                let net = Net::from_entries(kept.net, kept.entries).ok()?;
                Some((net, key))
            })
            .collect()
    }

    /// Replaces what's kept with `nets`.
    pub fn save(&self, nets: &[(Net, SecretKey)]) -> io::Result<()> {
        let kept: Vec<Kept> = nets
            .iter()
            .map(|(net, key)| Kept {
                net: net.id(),
                key: key.to_hex(),
                entries: net.entries().cloned().collect(),
            })
            .collect();
        let text = serde_json::to_string_pretty(&kept).map_err(io::Error::other)?;
        self.write_private(&self.path(), &text)
    }

    /// Only this user can read the file: the keys in it are what let this client in.
    fn write_private(&self, path: &Path, text: &str) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let temp = path.with_extension("tmp");
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        // Replacing in one step means a crash can't leave half a file.
        fs::rename(&temp, path)
    }
}

/// Where this machine's daemon keeps its key in its net, if it runs with the default data
/// directory.
pub fn machine_key_path() -> Option<PathBuf> {
    Some(
        dirs::data_dir()?
            .join(Channel::current().dir_name())
            .join("net.key"),
    )
}

/// The key this machine's daemon proves in its net, if this user can read it.
pub(crate) fn read_machine_key(path: &Path) -> Option<SecretKey> {
    SecretKey::from_hex(&fs::read_to_string(path).ok()?).ok()
}

/// What the net lists this client as when it joins.
pub fn this_machine_name() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

#[cfg(test)]
mod tests {
    use net::Address;

    use super::*;

    #[test]
    fn nets_and_their_keys_are_kept_privately() {
        let dir = tempfile::tempdir().unwrap();
        let store = ClientStore::new(dir.path().join("client"));
        assert!(store.nets().is_empty());

        let daemon = SecretKey::generate();
        let address = Address {
            host: "devbox.tail1234.ts.net".to_owned(),
            port: 7768,
        };
        let mut net = Net::create(&daemon, "tail1234.ts.net", "devbox", address, 1).unwrap();
        let phone = SecretKey::generate();
        net.add(&daemon, phone.public(), "phone", None, daemon.public(), 2)
            .unwrap();
        store.save(&[(net.clone(), phone.clone())]).unwrap();

        let kept = ClientStore::new(dir.path().join("client")).nets();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].0.id(), net.id());
        assert_eq!(kept[0].0.members(), net.members());
        assert_eq!(kept[0].1.public(), phone.public());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join("client/nets.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
