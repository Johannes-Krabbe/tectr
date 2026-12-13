//! Where this machine is in its tailnet, from `tailscale status --json`.

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

/// How the daemon finds its tailnet.
#[derive(Debug, Clone, Default)]
pub enum Tailnet {
    /// Asks the Tailscale CLI.
    #[default]
    System,
    /// Only for tests: listens on loopback without checking where a connection comes
    /// from, and reports this domain as its tailnet's. A port of 0 picks a free one.
    Loopback { domain: String, port: u16 },
}

/// This machine in its tailnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The tailnet's MagicDNS domain, like `tail1234.ts.net`.
    pub domain: String,
    /// This machine's full name in it, like `devbox.tail1234.ts.net`.
    pub host: String,
    /// The addresses to listen on.
    pub ips: Vec<IpAddr>,
}

impl Tailnet {
    pub fn is_loopback(&self) -> bool {
        matches!(self, Tailnet::Loopback { .. })
    }

    pub async fn status(&self) -> Result<Status, String> {
        match self {
            Tailnet::Loopback { domain, .. } => Ok(Status {
                domain: domain.clone(),
                host: Ipv4Addr::LOCALHOST.to_string(),
                ips: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            }),
            Tailnet::System => system_status().await,
        }
    }
}

/// Whether `ip` is an address Tailscale gives out: 100.64.0.0/10, or fd7a:115c:a1e0::/48.
pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            a == 100 && (64..128).contains(&b)
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(ip) => is_tailscale_ip(IpAddr::V4(ip)),
            None => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        },
    }
}

/// Where the CLI is: inside the Mac app, which is how most Macs have it, or on the PATH.
fn cli() -> Option<PathBuf> {
    let known = [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/usr/bin/tailscale",
        "/usr/sbin/tailscale",
    ];
    known
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
        .or_else(|| {
            std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join("tailscale"))
                    .find(|path| path.is_file())
            })
        })
}

async fn system_status() -> Result<Status, String> {
    let cli = cli().ok_or("Tailscale isn't installed")?;
    let output = tokio::process::Command::new(cli)
        .args(["status", "--json"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(5), output)
        .await
        .map_err(|_| "Tailscale didn't answer")?
        .map_err(|error| format!("couldn't ask Tailscale: {error}"))?;
    // It prints the status even when it exits with an error, such as while stopped.
    parse(&String::from_utf8_lossy(&output.stdout))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Json {
    #[serde(default)]
    backend_state: String,
    #[serde(rename = "Self")]
    this: Option<Peer>,
    current_tailnet: Option<CurrentTailnet>,
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Peer {
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<IpAddr>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CurrentTailnet {
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: String,
    #[serde(rename = "MagicDNSEnabled", default)]
    magic_dns_enabled: bool,
}

fn parse(json: &str) -> Result<Status, String> {
    let status: Json =
        serde_json::from_str(json).map_err(|_| "Tailscale isn't running".to_owned())?;
    if status.backend_state != "Running" {
        return Err(match status.backend_state.as_str() {
            "NeedsLogin" | "NeedsMachineAuth" => "Tailscale needs you to log in",
            _ => "Tailscale isn't connected",
        }
        .to_owned());
    }
    let (Some(this), Some(tailnet)) = (status.this, status.current_tailnet) else {
        return Err("Tailscale isn't connected".to_owned());
    };
    let domain = if tailnet.magic_dns_suffix.is_empty() {
        status.magic_dns_suffix
    } else {
        tailnet.magic_dns_suffix
    };
    let host = this.dns_name.trim_end_matches('.').to_owned();
    if !tailnet.magic_dns_enabled || domain.is_empty() || !host.ends_with(&format!(".{domain}")) {
        return Err(
            "MagicDNS is off in this tailnet. Turn it on in Tailscale's admin console".to_owned(),
        );
    }
    let ips: Vec<IpAddr> = this
        .tailscale_ips
        .into_iter()
        .filter(|ip| is_tailscale_ip(*ip))
        .collect();
    if ips.is_empty() {
        return Err("Tailscale gave this machine no address".to_owned());
    }
    Ok(Status { domain, host, ips })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = r#"{
        "Version": "1.90.0",
        "BackendState": "Running",
        "Self": {
            "HostName": "devbox",
            "DNSName": "devbox.tail1234.ts.net.",
            "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1234"]
        },
        "MagicDNSSuffix": "tail1234.ts.net",
        "CurrentTailnet": {
            "Name": "someone@example.com",
            "MagicDNSSuffix": "tail1234.ts.net",
            "MagicDNSEnabled": true
        }
    }"#;

    #[test]
    fn a_running_tailnet_gives_the_domain_name_and_addresses() {
        let status = parse(RUNNING).unwrap();
        assert_eq!(status.domain, "tail1234.ts.net");
        assert_eq!(status.host, "devbox.tail1234.ts.net");
        assert_eq!(
            status.ips,
            [
                "100.101.102.103".parse::<IpAddr>().unwrap(),
                "fd7a:115c:a1e0::1234".parse().unwrap()
            ]
        );
    }

    #[test]
    fn what_keeps_it_from_working_is_said_plainly() {
        let stopped = RUNNING.replace("\"Running\"", "\"Stopped\"");
        assert_eq!(parse(&stopped).unwrap_err(), "Tailscale isn't connected");
        let login = RUNNING.replace("\"Running\"", "\"NeedsLogin\"");
        assert!(parse(&login).unwrap_err().contains("log in"));
        let no_dns = RUNNING.replace("\"MagicDNSEnabled\": true", "\"MagicDNSEnabled\": false");
        assert!(parse(&no_dns).unwrap_err().contains("MagicDNS is off"));
        assert_eq!(parse("").unwrap_err(), "Tailscale isn't running");
    }

    #[test]
    fn only_tailscale_addresses_count() {
        for ip in [
            "100.64.0.1",
            "100.127.255.255",
            "fd7a:115c:a1e0::1",
            "::ffff:100.100.1.1",
        ] {
            assert!(is_tailscale_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "100.63.255.255",
            "100.128.0.0",
            "192.168.1.2",
            "127.0.0.1",
            "fd7a:115c:a1e1::1",
            "::1",
        ] {
            assert!(!is_tailscale_ip(ip.parse().unwrap()), "{ip}");
        }
    }
}
