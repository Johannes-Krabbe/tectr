//! Which agents this daemon can start, and how.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use protocol::PermissionMode;
use tokio::process::Command;

/// Pinned so that an upstream release can't break a running setup. Change it
/// deliberately, after checking the new adapter against the daemon.
const CLAUDE_ADAPTER: NpmAdapter = NpmAdapter {
    label: "Claude",
    directory: "claude-agent-acp",
    package: "@agentclientprotocol/claude-agent-acp",
    version: "0.100.0",
    entry: "node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js",
};
const CODEX_ADAPTER: NpmAdapter = NpmAdapter {
    label: "Codex",
    directory: "codex-acp",
    package: "@zed-industries/codex-acp",
    version: "0.16.0",
    entry: "node_modules/.bin/codex-acp",
};
const MIN_NODE_MAJOR: u32 = 22;

/// An ACP adapter published to npm, installed on demand into the data directory.
struct NpmAdapter {
    label: &'static str,
    directory: &'static str,
    package: &'static str,
    version: &'static str,
    /// What to run, relative to the install directory.
    entry: &'static str,
}

#[derive(Debug, Clone)]
pub enum AgentLauncher {
    /// The Claude adapter, installed on demand into the daemon's data directory.
    ClaudeAdapter,
    /// The Codex adapter, installed the same way. It uses the machine's Codex login.
    CodexAdapter,
    /// OpenCode speaks ACP itself, through `opencode acp`.
    OpenCode,
    /// Antigravity speaks ACP itself, through `agy acp`.
    Antigravity,
    /// Any other command that speaks ACP on stdio.
    Command { program: PathBuf, args: Vec<String> },
}

pub fn default_agents() -> BTreeMap<String, AgentLauncher> {
    BTreeMap::from([
        ("claude".to_owned(), AgentLauncher::ClaudeAdapter),
        ("codex".to_owned(), AgentLauncher::CodexAdapter),
        ("opencode".to_owned(), AgentLauncher::OpenCode),
        ("antigravity".to_owned(), AgentLauncher::Antigravity),
    ])
}

impl AgentLauncher {
    /// Returns the program and arguments to run, installing the adapter first
    /// if needed. The caller must not run two installs at the same time.
    pub async fn resolve(&self, data_dir: &Path) -> Result<(PathBuf, Vec<String>)> {
        match self {
            Self::Command { program, args } => Ok((program.clone(), args.clone())),
            Self::OpenCode => Ok((PathBuf::from("opencode"), vec!["acp".to_owned()])),
            Self::Antigravity => Ok((PathBuf::from("agy"), vec!["acp".to_owned()])),
            Self::CodexAdapter => Ok((install_adapter(data_dir, &CODEX_ADAPTER).await?, vec![])),
            Self::ClaudeAdapter => {
                check_node().await?;
                let entry = install_adapter(data_dir, &CLAUDE_ADAPTER).await?;
                Ok((PathBuf::from("node"), vec![entry.display().to_string()]))
            }
        }
    }

    /// What people call this agent. `agent` is the name it was configured under.
    pub fn display_name(&self, agent: &str) -> String {
        match self {
            Self::ClaudeAdapter => "Claude Code".to_owned(),
            Self::CodexAdapter => "Codex".to_owned(),
            Self::OpenCode => "OpenCode".to_owned(),
            Self::Antigravity => "Antigravity".to_owned(),
            Self::Command { .. } => agent.to_owned(),
        }
    }

    /// Whether asking this agent what it offers is harmless enough to do unprompted.
    /// Each time OpenCode is asked, it adds an empty session to the person's history.
    pub fn refreshes_on_start(&self) -> bool {
        !matches!(self, Self::OpenCode)
    }

    /// Why this agent can't run on this machine, if it can't. It starts nothing.
    pub async fn missing(&self) -> Option<String> {
        let not_installed = |program, name| {
            (!on_path(program)).then(|| format!("{name} isn't installed on this device"))
        };
        match self {
            Self::Command { .. } => None,
            Self::OpenCode => not_installed("opencode", "OpenCode"),
            Self::Antigravity => not_installed("agy", "Antigravity"),
            Self::CodexAdapter => {
                not_installed("codex", "Codex").or_else(|| not_installed("npm", "npm"))
            }
            Self::ClaudeAdapter => match not_installed("claude", "Claude Code") {
                Some(reason) => Some(reason),
                None => check_node().await.err().map(|error| format!("{error:#}")),
            },
        }
    }

    /// tectr's permission modes, as this agent's own mode IDs. `None` means the
    /// agent has nothing that honors that mode.
    pub fn mode_id(&self, mode: PermissionMode) -> Option<&'static str> {
        match (self, mode) {
            (_, PermissionMode::Unknown) => None,
            // Approval is required to edit files, which is what manual promises.
            (Self::CodexAdapter, PermissionMode::Manual) => Some("read-only"),
            (Self::CodexAdapter, PermissionMode::Auto) => Some("auto"),
            (Self::CodexAdapter, PermissionMode::Yolo) => Some("full-access"),
            (Self::CodexAdapter, _) => None,
            // OpenCode's modes are build and plan, with no permission levels. In
            // build, its own config decides what needs asking, which is auto.
            (Self::OpenCode, PermissionMode::Auto) => Some("build"),
            (Self::OpenCode, PermissionMode::Plan) => Some("plan"),
            (Self::OpenCode, _) => None,
            // Antigravity's ACP server has four runtime modes; yolo runs in accept-edits
            // (unsandboxed) while tectr auto-approves every permission request it sends.
            (Self::Antigravity, PermissionMode::Manual) => Some("default"),
            (Self::Antigravity, PermissionMode::AcceptEdits) => Some("accept-edits"),
            (Self::Antigravity, PermissionMode::Auto) => Some("auto"),
            (Self::Antigravity, PermissionMode::Yolo) => Some("accept-edits"),
            (Self::Antigravity, PermissionMode::Plan) => Some("plan"),
            (_, PermissionMode::Manual) => Some("default"),
            (_, PermissionMode::AcceptEdits) => Some("acceptEdits"),
            (_, PermissionMode::Auto) => Some("auto"),
            (_, PermissionMode::Yolo) => Some("bypassPermissions"),
            (_, PermissionMode::Plan) => Some("plan"),
        }
    }

    /// Whether tectr itself answers every permission request for this mode, because the
    /// agent has no runtime bypass mode of its own.
    pub fn auto_approves(&self, mode: PermissionMode) -> bool {
        matches!((self, mode), (Self::Antigravity, PermissionMode::Yolo))
    }

    /// The mode an agent's own mode ID stands for, if it's one tectr offers.
    pub fn mode_for_id(&self, id: &str) -> Option<PermissionMode> {
        PermissionMode::ALL
            .into_iter()
            .find(|mode| !self.auto_approves(*mode) && self.mode_id(*mode) == Some(id))
    }

    /// Claude's adapter, which passes on Claude Code's own messages when asked. A command
    /// could be Claude's adapter too, which tests use, and asking costs nothing elsewhere.
    pub fn is_claude(&self) -> bool {
        matches!(self, Self::ClaudeAdapter | Self::Command { .. })
    }
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// The Claude adapter runs on Node, so a daemon that uses it needs Node too.
pub async fn check_node() -> Result<()> {
    let output = Command::new("node").arg("--version").output().await.context(
        "Node.js wasn't found on PATH. The Claude adapter needs Node 22 or newer on this machine",
    )?;
    let version = String::from_utf8_lossy(&output.stdout);
    let major = version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok());
    match major {
        Some(major) if major >= MIN_NODE_MAJOR => Ok(()),
        _ => bail!(
            "the Claude adapter needs Node {MIN_NODE_MAJOR} or newer, found {}",
            version.trim()
        ),
    }
}

/// The Claude Code the Claude adapter ships with and runs, installing the adapter first if
/// needed. The caller must not run two installs at the same time.
pub async fn bundled_claude_code(data_dir: &Path) -> Result<PathBuf> {
    install_adapter(data_dir, &CLAUDE_ADAPTER).await?;
    let install_dir = data_dir
        .join("adapters")
        .join(CLAUDE_ADAPTER.directory)
        .join(CLAUDE_ADAPTER.version);
    // The same packages the adapter looks for: a native binary for each platform, an
    // optional dependency of the SDK, which npm may not hoist.
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    let packages = match std::env::consts::OS {
        "macos" => vec![format!("claude-agent-sdk-darwin-{arch}")],
        "linux" => vec![
            format!("claude-agent-sdk-linux-{arch}"),
            format!("claude-agent-sdk-linux-{arch}-musl"),
        ],
        other => vec![format!("claude-agent-sdk-{other}-{arch}")],
    };
    let roots = [
        install_dir.join("node_modules"),
        install_dir
            .join("node_modules/@anthropic-ai/claude-agent-sdk")
            .join("node_modules"),
    ];
    roots
        .iter()
        .flat_map(|root| {
            packages
                .iter()
                .map(move |package| root.join("@anthropic-ai").join(package).join("claude"))
        })
        .find(|binary| binary.is_file())
        .with_context(|| {
            format!(
                "the Claude adapter in {} has no Claude Code for this platform",
                install_dir.display()
            )
        })
}

async fn install_adapter(data_dir: &Path, adapter: &NpmAdapter) -> Result<PathBuf> {
    let versions = data_dir.join("adapters").join(adapter.directory);
    let install_dir = versions.join(adapter.version);
    let entry = install_dir.join(adapter.entry);
    if tokio::fs::try_exists(&entry).await? {
        return Ok(entry);
    }

    // Install into a temporary directory, so an interrupted install never
    // looks like a finished one.
    let partial = versions.join(format!("{}.partial", adapter.version));
    if tokio::fs::try_exists(&partial).await? {
        tokio::fs::remove_dir_all(&partial).await?;
    }
    tokio::fs::create_dir_all(&partial).await?;

    tracing::info!(
        adapter = adapter.label,
        version = adapter.version,
        "installing an agent adapter"
    );
    let output = Command::new("npm")
        .arg("install")
        .arg("--prefix")
        .arg(&partial)
        .args([
            "--no-audit",
            "--no-fund",
            "--ignore-scripts",
            "--save-exact",
        ])
        .arg(format!("{}@{}", adapter.package, adapter.version))
        .output()
        .await
        .with_context(|| {
            format!(
                "failed to run npm, which installs the {} adapter",
                adapter.label
            )
        })?;
    if !output.status.success() {
        bail!(
            "failed to install the {} adapter: {}",
            adapter.label,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    tokio::fs::rename(&partial, &install_dir).await?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_map_to_what_each_agent_offers() {
        let custom = AgentLauncher::Command {
            program: "agent".into(),
            args: vec![],
        };
        for agent in [
            &AgentLauncher::ClaudeAdapter,
            &AgentLauncher::CodexAdapter,
            &custom,
        ] {
            for mode in [
                PermissionMode::Manual,
                PermissionMode::Auto,
                PermissionMode::Yolo,
            ] {
                assert!(agent.mode_id(mode).is_some());
            }
            assert_eq!(agent.mode_id(PermissionMode::Unknown), None);
        }
        // OpenCode has no permission levels, so it must not claim manual or yolo.
        assert_eq!(
            AgentLauncher::OpenCode.mode_id(PermissionMode::Auto),
            Some("build")
        );
        assert_eq!(
            AgentLauncher::OpenCode.mode_id(PermissionMode::Manual),
            None
        );
        assert_eq!(AgentLauncher::OpenCode.mode_id(PermissionMode::Yolo), None);

        // Antigravity has four runtime modes, plus yolo via accept-edits + client auto-approve.
        assert_eq!(
            AgentLauncher::Antigravity.mode_id(PermissionMode::Manual),
            Some("default")
        );
        assert_eq!(
            AgentLauncher::Antigravity.mode_id(PermissionMode::AcceptEdits),
            Some("accept-edits")
        );
        assert_eq!(
            AgentLauncher::Antigravity.mode_id(PermissionMode::Auto),
            Some("auto")
        );
        assert_eq!(
            AgentLauncher::Antigravity.mode_id(PermissionMode::Yolo),
            Some("accept-edits")
        );
        assert_eq!(
            AgentLauncher::Antigravity.mode_id(PermissionMode::Plan),
            Some("plan")
        );
        assert!(AgentLauncher::Antigravity.auto_approves(PermissionMode::Yolo));
        assert!(!AgentLauncher::Antigravity.auto_approves(PermissionMode::AcceptEdits));
        assert_eq!(
            AgentLauncher::Antigravity.mode_for_id("accept-edits"),
            Some(PermissionMode::AcceptEdits)
        );
        assert_eq!(AgentLauncher::Antigravity.mode_for_id("acceptEdits"), None);
    }
}
