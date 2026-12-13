// The webview's view of the engine. These types mirror crates/protocol and are
// written by hand for now. Unknown values from newer daemons arrive as "unknown".

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState, useSyncExternalStore } from "react";
import { trackRequests } from "./requests";

export type PermissionMode =
  | "manual"
  | "accept_edits"
  | "auto"
  | "yolo"
  | "plan"
  | "unknown";

export type SessionStatus =
  | "starting"
  | "ready"
  | "working"
  | "waiting_for_you"
  | "done"
  | "failed"
  | "stopped"
  | "unknown";

/** One agent run, in its topic's folder. */
export interface Session {
  id: string;
  agent: string;
  mode: PermissionMode;
  model: string | null;
  effort?: string | null;
  status: SessionStatus;
  title: string | null;
  /** A turn finished and nobody has looked at it yet, on any client. */
  unread?: boolean;
  /** Puts its tab in order among the topic's other tabs. */
  opened_at_ms?: number;
}

export type TerminalStatus = "running" | "stopped" | "exited" | "unknown";

/** A shell in its topic's folder. */
export interface Terminal {
  id: string;
  /** What the program in it last called it. */
  title?: string | null;
  /** Stopped: no shell since the daemon started, and showing it starts one. Exited: its shell
   * failed, and typing starts another. */
  status: TerminalStatus;
  opened_at_ms: number;
}

/** What a diff compares: the folder against its last commit, or everything since its branch
 * left its base. */
export type DiffScope = { kind: "uncommitted" } | { kind: "branch" } | { kind: "unknown" };

/** A tab showing what changed in its topic's folder. */
export interface Diff {
  id: string;
  scope: DiffScope;
  opened_at_ms: number;
  /** Changes whenever what it shows does. Read that with `read_diff`. */
  revision?: number;
}

export interface DiffContent {
  revision: number;
  /** What the branch scope compares with, like `main`. */
  base?: string | null;
  /** The last commit's message, which amending starts from. Only in the uncommitted scope. */
  head_message?: string | null;
  /** In the uncommitted scope, the staged files come before the rest. A file can be in both. */
  files: FileDiff[];
}

export type FileStatus =
  | "added"
  | "deleted"
  | "modified"
  | "renamed"
  | "copied"
  | "untracked"
  | "unknown";

export interface FileDiff {
  /** Where it is now, or was for a deleted file. */
  path: string;
  /** Where a renamed or copied file came from. */
  old_path?: string | null;
  status: FileStatus;
  /** In the uncommitted scope, this is what's staged rather than what isn't. */
  staged?: boolean;
  added: number;
  removed: number;
  body: FileBody;
}

/** Too large: its counts are right, but its lines weren't sent. */
export type FileBody =
  | { kind: "text"; hunks: Hunk[] }
  | { kind: "binary" }
  | { kind: "too_large" }
  | { kind: "unknown" };

export interface Hunk {
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  /** What git says the hunk is in, such as the function around it. */
  context?: string;
  /** As in a unified diff: each starts with a space, `+` or `-`. One starting with `\` says
   * the line before it ends its file without a newline. */
  lines: string[];
}

/** A client's colors as `#rrggbb`, which programs ask a terminal for. */
export interface TerminalColors {
  foreground: string;
  background: string;
  cursor: string;
  /** The 16 ANSI colors, black to bright white. */
  palette: string[];
}

/** A slash command an agent offers. Sending `/name`, and anything after it, runs it. */
export interface AgentCommand {
  name: string;
  description: string;
  /** What to type after it, for a command that takes input. */
  hint?: string | null;
}

export interface Worktree {
  id: string;
  path: string;
  /** What it has checked out now, which an agent can change. `HEAD` when that's no branch. */
  branch: string;
}

/** All its tabs work in one folder at a time. */
export interface Topic {
  id: string;
  name: string;
  /** The folder its tabs work in, one of `worktrees`. */
  worktree_id: string;
  /** Every folder it has worked in and still has. One at the repo's own path is the repo. */
  worktrees: Worktree[];
  sessions: Session[];
  /** Left out while it has none. */
  terminals?: Terminal[];
  /** Left out while it has none. */
  diffs?: Diff[];
}

export type MoveTarget =
  | { kind: "new_worktree" }
  | { kind: "root" }
  | { kind: "worktree"; worktree_id: string };

/** What archiving a topic would lose. */
export interface ArchiveRisk {
  /** Agents starting, working or waiting, which archiving stops. */
  running: number;
  /** Only worktrees with something to lose. */
  worktrees: WorktreeRisk[];
}

export interface WorktreeRisk {
  path: string;
  /** The branch tectr made for the worktree, which archiving deletes. */
  branch: string;
  uncommitted: number;
  /** Commits that no other branch or remote has. */
  unpushed: number;
}

export interface ArchivedTopic {
  id: string;
  workspace_id: string;
  name: string;
  archived_at_ms: number;
}

/** A workspace out of the app, with everything it had kept for when it's opened again. */
export interface ClosedWorkspace {
  id: string;
  name: string;
  path: string;
  closed_at_ms: number;
  /** How many topics come back with it, archived ones aside. */
  topics: number;
}

/** A conversation Claude Code or Codex keeps itself, which can be imported into a topic. */
export interface Conversation {
  /** The agent that carries it on. */
  agent: string;
  /** The agent's own ID for it. */
  id: string;
  title: string;
  /** The folder it was in. */
  cwd: string;
  updated_at_ms: number;
}

export interface Workspace {
  id: string;
  name: string;
  path: string;
  topics: Topic[];
  /** The library's MCP servers its agents get, by server ID. Left out while it has none. */
  mcp?: Record<string, WorkspaceMcp>;
}

/** How a workspace uses one of the library's MCP servers. */
export interface WorkspaceMcp {
  /** Off keeps the server and its profile in the list without giving it to agents. */
  enabled: boolean;
  /** Which of the server's profiles its agents use. Left out to use the server as it is. */
  profile_id?: string | null;
}

export interface ToolCallPatch {
  title?: string;
  kind?: string;
  status?: "pending" | "in_progress" | "completed" | "failed" | "unknown";
  /** What the agent passed the tool, as the agent shapes it. */
  input?: unknown;
  locations?: string[];
  content?: ToolCallContent[];
}

export type ToolCallContent =
  | { type: "text"; text: string }
  | { type: "diff"; path: string; old_text: string | null; new_text: string }
  | { type: "unknown" };

export interface PermissionOption {
  id: string;
  name: string;
  kind: "allow_once" | "allow_always" | "reject_once" | "reject_always" | "unknown";
}

export interface Approval {
  id: string;
  session_id: string;
  /** The subagent asking, if it isn't the session's own agent. */
  subagent?: string;
  tool_call: ToolCallPatch;
  options: PermissionOption[];
}

/** A form an agent wants filled in, such as Claude's multiple-choice questions. */
export interface Question {
  id: string;
  session_id: string;
  subagent?: string;
  message: string;
  fields?: QuestionField[];
  /** A page to open, after which the question is answered with accept. */
  url?: string;
}

export interface QuestionField {
  key: string;
  title?: string;
  description?: string;
  required?: boolean;
  kind: FieldKind;
}

export type FieldKind =
  | { type: "choice"; options: FieldOption[]; multiple?: boolean }
  | { type: "text" }
  | { type: "number"; integer?: boolean }
  | { type: "boolean" }
  | { type: "unknown" };

export interface FieldOption {
  value: string;
  label: string;
  description?: string;
}

export type QuestionAnswer =
  /** `note` is anything else to say, which the agent gets right after the answer. */
  | {
      action: "accept";
      values: Record<string, string | number | boolean | string[]>;
      note?: string;
    }
  | { action: "decline" }
  | { action: "cancel" }
  | { action: "unknown" };

/** One of an agent's own options, beyond the model, mode and effort. */
export interface AgentOption {
  id: string;
  name: string;
  description?: string;
  value: string;
  choices: { value: string; name: string }[];
}

export type TaskStatus = "running" | "completed" | "failed" | "stopped" | "unknown";

/** Work an agent runs in the background, such as a command it left running. */
export interface BackgroundTask {
  id: string;
  /** Like `shell`, `monitor` or `workflow`. */
  kind: string;
  description: string;
  command?: string;
  status: TaskStatus;
  summary?: string;
  output_file?: string;
  can_stop?: boolean;
  tool_call?: string;
}

export type PlanEntryStatus = "pending" | "in_progress" | "completed" | "unknown";

export interface PlanEntry {
  content: string;
  status: PlanEntryStatus;
}

export type SubagentStatus = "working" | "waiting_for_you" | "done" | "unknown";

export interface ProviderEffort {
  id: string;
  name: string;
}

export interface ProviderModel {
  id: string;
  name: string;
  efforts: ProviderEffort[];
}

/** An agent added to a device, with what it reported when last started. */
export interface Provider {
  agent: string;
  name: string;
  version: string | null;
  modes: PermissionMode[];
  models: ProviderModel[];
  default_model: string | null;
  default_effort?: string | null;
  recommended_model?: string | null;
  /** Whether it can copy a session, which branching from an answer needs. */
  can_fork?: boolean;
}

export interface ProviderCandidate {
  agent: string;
  name: string;
  missing: string | null;
}

/** A folder on a device. Not being a repo can also mean the daemon didn't look. */
export interface Folder {
  name: string;
  path: string;
  is_repo: boolean;
}

/** A GitHub repository the device's `gh` can see. */
export interface Repo {
  /** Like `owner/name`. */
  full_name: string;
  name: string;
  /** What to clone, over the protocol `gh` uses. */
  url: string;
}

/** A clone into a new workspace that's going, or that failed and waits to be dismissed. */
export interface RepoClone {
  name: string;
  /** Absolute. */
  path: string;
  url: string;
  /** What git is doing, like "Receiving objects", once it says. */
  phase?: string;
  percent?: number;
  /** Why it failed. Its folder is gone again by then. */
  error?: string;
}

/** An image in a prompt or a draft. Its bytes stay with the daemon: see `add_image` and
 * `read_image`. */
export interface PromptImage {
  /** The SHA-256 of its bytes, so the same image has the same ID on every device. */
  id: string;
  /** What the text calls it: `[Image #3]` is number 3. Numbers count up through a session. */
  number: number;
  mime: string;
  width: number;
  height: number;
}

/** What a device's daemon.lua decides. The values themselves are in the rest of its state. */
export interface DaemonConfig {
  path?: string;
  /** `name`, `keep_awake`, `agents.<agent>.model` and `agents.<agent>.effort`. */
  locked?: string[];
  problems?: string[];
}

export interface DaemonState {
  machine: { id: string; name: string };
  workspaces: Workspace[];
  approvals: Approval[];
  /** Forms agents asked to have filled in, across all sessions. */
  questions?: Question[];
  providers?: Provider[];
  /** What's typed for each session but not sent yet. */
  drafts?: Record<string, string>;
  /** The images in each session's draft. */
  draft_images?: Record<string, PromptImage[]>;
  /** The slash commands each session's agent last said it has. */
  commands?: Record<string, AgentCommand[]>;
  /** The options each session's agent offers beyond the model, mode and effort. */
  session_options?: Record<string, AgentOption[]>;
  /** Each session's background tasks that have a tab: the running ones, and ones that failed
   * until their tab is closed. */
  session_tasks?: Record<string, BackgroundTask[]>;
  /** Left out while every value is its default. */
  settings?: DeviceSettings;
  /** Until when someone asked the machine to stay awake, on the daemon's clock. Left out when
   * nobody did, and cleared once it has passed. */
  awake_until_ms?: number;
  /** The device's library of MCP servers. A workspace's agents get the ones it adds. */
  mcp_servers?: McpServer[];
  /** The net this device is in, if any. */
  net?: NetState;
  /** Devices waiting for the digits they show to be typed, oldest first. */
  join_requests?: JoinRequest[];
  /** Clones into new workspaces that are going or failed, oldest first. */
  clones?: RepoClone[];
  /** What the device's daemon.lua sets, which can't be changed here, and what's wrong with it. */
  config?: DaemonConfig;
}

export interface JoinRequest {
  key: string;
  name: string;
}

/** A set of devices that trust each other completely, inside one Tailscale tailnet. */
export interface NetState {
  id: string;
  /** The tailnet's MagicDNS domain, like `tail1234.ts.net`. */
  domain: string;
  /** This device's key in the net. */
  key: string;
  /** In the order they joined. */
  members: NetMember[];
  /** The signed entries, which only the engine reads. */
  entries: string[];
  /** Why members can't reach the daemon right now, such as Tailscale being off. */
  problem?: string;
}

export interface NetMember {
  key: string;
  name: string;
  /** Where its daemon listens, as `host:port`. Left out for a device with no daemon. */
  address?: string;
  added_at_ms: number;
  /** Who added it. Left out for the member that started the net. */
  added_by?: string;
}

/** A net as the engine knows it: this machine's daemon's, or one this app joined itself. */
export interface NetView {
  id: string;
  domain: string;
  /** This app's key in the net. */
  key: string;
  members: NetMember[];
  /** Whether it's this machine's daemon's net. */
  machine: boolean;
}

/** How agents reach an MCP server. Values may name the daemon's environment as `${NAME}`. */
export type McpTransport =
  | { type: "stdio"; command: string; args?: string[]; env?: Record<string, string> }
  | {
      type: "http";
      url: string;
      headers?: Record<string, string>;
      /** For a server that doesn't register clients by itself. */
      oauth_client_id?: string | null;
    }
  /** A claude.ai connector, which only Claude agents get. The address is the service's own. */
  | { type: "claude_connector"; url: string }
  /** A ChatGPT app, which only Codex agents get. */
  | { type: "codex_app"; id: string }
  | { type: "unknown" };

/** Whether the daemon holds a login. Left out while it's `none`. */
export type McpAuth = "none" | "needs_login" | "logged_in" | "unknown";

/** An MCP server in the device's library. Agents get the ones their workspace adds. */
export interface McpServer {
  id: string;
  name: string;
  transport: McpTransport;
  /** Its logins or sets of values, for workspaces to choose between. Left out while it has none. */
  profiles?: McpProfile[];
  /** It turned the daemon away without a login, so agents need a logged in profile. */
  needs_login?: boolean;
}

/** One way of using a server: a login for an HTTP server, values for either kind. */
export interface McpProfile {
  id: string;
  name: string;
  /** Laid over the server's env for a stdio server, and its headers for an HTTP one. */
  values?: Record<string, string>;
  auth?: McpAuth;
}

/** A device's own settings. A field left out keeps its default. */
export interface DeviceSettings {
  /** Defaults to on. */
  keep_awake?: boolean;
}

export type Connection =
  | { state: "connecting" }
  /** Stalled: it hasn't answered for a while. Commands still go out, and either it answers or
   * the connection drops and they fail. */
  | { state: "online"; stalled: boolean }
  | { state: "offline"; reason: string }
  /** It refused during one of the brief wakes a sleeping Mac has, and hasn't answered since. */
  | { state: "asleep" }
  /** Its name doesn't resolve, so this machine is on another tailnet than the net's. */
  | { state: "not_on_tailnet"; tailnet: string }
  | { state: "incompatible"; daemon_min: number; daemon_max: number };

export interface Device {
  url: string;
  /** The net it's in, if any. */
  net: string | null;
  connection: Connection;
  state: DaemonState | null;
  last_seen_ms: number | null;
}

export interface SessionRef {
  machine_id: string;
  session_id: string;
}

export type SessionEventKind =
  | { event: "status_changed"; status: SessionStatus }
  | { event: "agent_ready"; name: string; version: string | null; current_mode: string | null }
  | { event: "user_prompt"; text: string; images?: PromptImage[] }
  | { event: "agent_message"; text: string }
  | { event: "agent_thought"; text: string }
  | { event: "tool_call"; id: string; tool: ToolCallPatch }
  | { event: "tool_call_update"; id: string; tool: ToolCallPatch }
  | { event: "permission_requested"; approval: Approval }
  | {
      event: "permission_resolved";
      approval_id: string;
      outcome: { outcome: "selected"; option_id: string } | { outcome: "cancelled" | "unknown" };
    }
  /** `last_message` is where a branch from this answer starts, when the agent says. */
  | { event: "turn_ended"; stop_reason: string; last_message?: string }
  | { event: "error"; message: string }
  | { event: "question_asked"; question: Question }
  | { event: "question_answered"; question_id: string; answer: QuestionAnswer }
  /** The agent's todo list, replaced whole each time. */
  | { event: "plan"; entries: PlanEntry[] }
  /** A plan in Markdown, replacing any earlier one with the same ID. */
  | { event: "plan_document"; id: string; text: string }
  | { event: "usage"; used: number; size: number; cost?: { amount: number; currency: string } }
  | {
      event: "notice";
      severity: "info" | "warning" | "error" | "unknown";
      title: string;
      description?: string;
    }
  /** Later ones with the same ID replace it. */
  | {
      event: "compaction";
      id: string;
      status: "in_progress" | "completed" | "failed" | "cancelled" | "unknown";
      summary?: string;
      error?: string;
    }
  /** What the agent expects to be sent next. Missing takes back the last one. */
  | { event: "suggestion"; text?: string }
  /** A subagent, or what changed about it. A field left out is unchanged. */
  | {
      event: "subagent";
      id: string;
      title?: string;
      description?: string;
      status?: SubagentStatus;
    }
  /** Between the agent and a subagent. `from` and `to` are subagent IDs, missing for the
   * agent itself. A later one with the same ID replaces it. */
  | { event: "session_message"; id: string; from?: string; to?: string; text: string }
  /** Replaces any earlier one with the same task ID. */
  | { event: "task"; task: BackgroundTask }
  | { event: "shell"; command: string; output: string; exit_code?: number }
  | { event: "unknown" };

export type SessionEvent = {
  seq: number;
  at_ms: number;
  kind: SessionEventKind;
  /** The subagent it happened in. Missing for the session's own agent. */
  subagent?: string;
};

export type Command =
  | { command: "add_workspace"; path: string }
  | { command: "create_workspace"; path: string }
  | { command: "close_workspace"; workspace_id: string; force?: boolean }
  | { command: "open_workspace"; workspace_id: string }
  /** `index` counts the device's other open workspaces, so the order is the same everywhere. */
  | { command: "reorder_workspace"; workspace_id: string; index: number }
  | { command: "list_closed_workspaces" }
  | { command: "remove_workspace"; workspace_id: string; force?: boolean }
  | { command: "list_folders"; path: string }
  /** Answered with `repos`, from a list the daemon keeps for a few minutes. */
  | { command: "list_repos" }
  /** Answered with `workspace` once the clone is done, which can take minutes. */
  | { command: "clone_workspace"; url: string; path: string }
  | { command: "dismiss_clone"; path: string }
  | { command: "create_topic"; workspace_id: string; name: string | null; at_root: boolean }
  | { command: "rename_topic"; topic_id: string; name: string }
  /** Within its workspace, counting its other open topics. */
  | { command: "reorder_topic"; topic_id: string; index: number }
  | { command: "archive_topic"; topic_id: string; force?: boolean }
  | { command: "restore_topic"; topic_id: string }
  | { command: "list_archived_topics" }
  | { command: "move_topic"; topic_id: string; to: MoveTarget; force?: boolean }
  | {
      command: "start_session";
      topic_id: string;
      agent: string;
      mode: PermissionMode;
      model: string | null;
      effort?: string | null;
    }
  | { command: "send_prompt"; session_id: string; text: string; images?: PromptImage[] }
  /** Base64 data, answered with `image_added`. */
  | { command: "add_image"; mime: string; data: string }
  /** A thumbnail is a copy at most 640 px on its long side, or the image if it's smaller. */
  | { command: "read_image"; id: string; thumbnail?: boolean }
  | { command: "cancel_turn"; session_id: string }
  | { command: "answer_approval"; approval_id: string; option_id: string }
  | { command: "answer_question"; question_id: string; answer: QuestionAnswer }
  | { command: "stop_subagent"; session_id: string; subagent: string }
  | { command: "stop_task"; session_id: string; task_id: string }
  /** Answered with `task_output`. */
  | { command: "read_task_output"; session_id: string; task_id: string }
  /** Stops it first if it's still running. */
  | { command: "close_task"; session_id: string; task_id: string }
  | { command: "set_session_option"; session_id: string; option_id: string; value: string }
  /** Answered with `files`, best first. */
  | { command: "list_files"; session_id: string; query: string }
  /** A command typed with `!`. Its output goes to the agent with the next prompt. */
  | { command: "run_shell"; session_id: string; line: string }
  | { command: "rename_machine"; name: string }
  | { command: "set_device_settings"; settings: DeviceSettings }
  /** Keeps the machine awake for this long from now, whatever its agents do. Null stops early. */
  | { command: "keep_awake_for"; seconds: number | null }
  | { command: "detect_providers" }
  | { command: "add_provider"; agent: string }
  | { command: "remove_provider"; agent: string }
  | {
      command: "set_provider_defaults";
      agent: string;
      model: string | null;
      effort: string | null;
    }
  | {
      command: "set_session_settings";
      session_id: string;
      mode: PermissionMode;
      model: string | null;
      effort: string | null;
    }
  | { command: "set_unread"; session_id: string; unread: boolean }
  | { command: "set_draft"; session_id: string; text: string; images?: PromptImage[] }
  | { command: "close_session"; session_id: string; force?: boolean }
  | { command: "open_terminal"; topic_id: string; cols: number; rows: number }
  | { command: "close_terminal"; terminal_id: string }
  | { command: "open_diff"; topic_id: string; scope: DiffScope }
  | { command: "close_diff"; diff_id: string }
  | { command: "set_diff_scope"; diff_id: string; scope: DiffScope }
  /** Answered with `diff_content`. */
  | { command: "read_diff"; diff_id: string }
  /** Unstaging a renamed file needs both its paths. */
  | { command: "stage_files"; diff_id: string; paths: string[]; stage: boolean }
  /** The hunk as `read_diff` sent it, from the side it's on now. Fails if the file changed. */
  | { command: "stage_hunk"; diff_id: string; path: string; hunk: Hunk; stage: boolean }
  /** Untracked files are deleted. */
  | { command: "discard_files"; diff_id: string; paths: string[] }
  | { command: "discard_hunk"; diff_id: string; path: string; hunk: Hunk }
  /** Amending with an empty message keeps the last commit's. */
  | { command: "commit"; diff_id: string; message: string; amend?: boolean }
  | {
      command: "save_mcp_server";
      /** Changes the server it names, or else adds one to the library. */
      id?: string;
      name: string;
      transport: McpTransport;
    }
  | { command: "remove_mcp_server"; id: string }
  | {
      command: "save_mcp_profile";
      server_id: string;
      /** Changes the profile it names, or else adds one. */
      id?: string;
      name: string;
      values?: Record<string, string>;
    }
  | { command: "remove_mcp_profile"; server_id: string; id: string }
  /** Replaces the whole list. */
  | { command: "set_workspace_mcp"; workspace_id: string; servers: Record<string, WorkspaceMcp> }
  | { command: "login_mcp_server"; id: string; profile_id: string }
  | { command: "complete_mcp_login"; state: string; code: string }
  | { command: "logout_mcp_server"; id: string; profile_id: string }
  | { command: "import_mcp_servers" }
  | { command: "refresh_mcp_connectors" }
  | { command: "list_conversations" }
  | { command: "import_conversation"; topic_id: string; agent: string; id: string }
  /** `after_seq` is the answer's `turn_ended`. Answered with `session`. */
  | { command: "fork_session"; session_id: string; after_seq?: number }
  /** Replaces the tab, going back to just before the message at `prompt_seq`. Answered with
   * `session`. */
  | { command: "redo_prompt"; session_id: string; prompt_seq: number }
  | { command: "create_net" }
  /** Answered with `join_code`. */
  | { command: "start_adding_device" }
  /** Answered with `device_added`. */
  | { command: "confirm_device"; digits: string }
  | { command: "stop_adding_device" }
  /** This device's own key leaves the net. */
  | { command: "remove_net_member"; key: string }
  /** Answered with `joining`, once the device that showed the code has the request. */
  | { command: "join_net"; code: string }
  /** Resolves once the digits are typed in the net. */
  | { command: "finish_joining_net" }
  | { command: "cancel_joining_net" };

export type CommandOutput =
  | { output: "workspace"; workspace: Workspace }
  | { output: "topic"; workspace_id: string; topic: Topic }
  | { output: "session"; topic_id: string; session: Session }
  | { output: "terminal"; topic_id: string; terminal: Terminal }
  | { output: "diff"; topic_id: string; diff: Diff }
  | { output: "diff_content"; content: DiffContent }
  | { output: "provider_candidates"; candidates: ProviderCandidate[] }
  | { output: "provider"; provider: Provider }
  | { output: "folders"; folders: Folder[] }
  /** Most recently pushed first. `problem` says why there are none. */
  | { output: "repos"; repos: Repo[]; problem?: string }
  | { output: "archive_risk"; risk: ArchiveRisk }
  | { output: "archived_topics"; topics: ArchivedTopic[] }
  | { output: "closed_workspaces"; workspaces: ClosedWorkspace[] }
  | { output: "mcp_server"; server: McpServer }
  | { output: "mcp_profile"; profile: McpProfile }
  /** Where the browser has to go to log in. */
  | { output: "mcp_login"; url: string }
  /** The names added, and why each one left out was. */
  | { output: "mcp_import"; added: string[]; skipped: string[] }
  /** The connectors added and removed, and why an agent's couldn't be listed. */
  | { output: "mcp_connectors"; added: string[]; removed: string[]; problems: string[] }
  /** Newest first. */
  | { output: "conversations"; conversations: Conversation[] }
  | { output: "image_added"; id: string }
  /** Base64. A thumbnail can be a different type from its image. */
  | { output: "image"; data: string; mime: string }
  /** A code that lets a device ask to join until it expires. */
  | { output: "join_code"; code: string; expires_at_ms: number }
  | { output: "device_added"; member: NetMember }
  /** The digits to type in the net, and the name of the device that showed the code. */
  | { output: "joining"; digits: string; name: string }
  /** The end of what a background task wrote. */
  | { output: "task_output"; text: string; truncated: boolean }
  /** Relative to the session's folder. */
  | { output: "files"; paths: string[] }
  | { output: "done" }
  | { output: "unknown" };

const requests = trackRequests<Command, CommandOutput>((machineId, command) =>
  invoke("request", { machineId, command }),
);

/** Rejects with the daemon's message, which is written to be shown as is. A command sent again
 * before its answer is back is the same press, and gets the same answer. */
export function request(machineId: string, command: Command): Promise<CommandOutput> {
  return requests.request(machineId, command);
}

/** How long a command goes unanswered before the wait is worth showing. A device that's there
 * answers sooner, even over a relay. */
const WAIT_SHOWN_MS = 1000;

/** Whether a device has kept a command waiting long enough to say so. */
export function useWaiting(machineId: string | undefined): boolean {
  const since = useSyncExternalStore(requests.subscribe, () =>
    machineId === undefined ? null : requests.waitingSince(machineId),
  );
  const [late, setLate] = useState(false);
  useEffect(() => {
    setLate(false);
    if (since === null) return;
    const timer = setTimeout(() => setLate(true), Math.max(0, since + WAIT_SHOWN_MS - Date.now()));
    return () => clearTimeout(timer);
  }, [since]);
  return since !== null && late;
}

/** Tries the devices that aren't connected again now, instead of after their wait. */
export function reconnect(): Promise<void> {
  return invoke("reconnect");
}

/** Asks the device that showed `code` to let this app into its net, for a machine with no
 * daemon of its own. The answer is the digits to type in the net, and `finishJoin` waits for
 * that. */
export function joinNet(code: string): Promise<{ digits: string; name: string }> {
  return invoke("join_net", { code });
}

/** Resolves once the digits are typed in the net, which is then kept. */
export function finishJoin(): Promise<void> {
  return invoke("finish_join");
}

/** Stops the join under way, which takes this app off the device's waiting list. */
export function stopJoin(): Promise<void> {
  return invoke("stop_join");
}

/** Removes a member from a net this app joined on its own. */
export function removeMember(net: string, key: string): Promise<void> {
  return invoke("remove_member", { net, key });
}

/** Leaves a net this app joined on its own. */
export function leaveNet(net: string): Promise<void> {
  return invoke("leave_net", { net });
}

export function errorText(error: unknown): string {
  return typeof error === "string" ? error : String(error);
}

/** The device tree, kept current. It listens before reading, so no change is missed. */
export function useDevices(): Device[] {
  const [devices, setDevices] = useState<Device[]>([]);
  useEffect(() => {
    let latest = 0;
    let active = true;
    const read = async () => {
      const id = ++latest;
      const next = await invoke<Device[]>("devices");
      if (active && id === latest) setDevices(next);
    };
    const stop = listen<boolean>("engine-changed", (event) => {
      if (event.payload) void read();
    });
    void stop.then(read);
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten());
    };
  }, []);
  return devices;
}

/** The nets this app is in, kept current. */
export function useNets(): NetView[] {
  const [nets, setNets] = useState<NetView[]>([]);
  useEffect(() => {
    let latest = 0;
    let active = true;
    const read = async () => {
      const id = ++latest;
      const next = await invoke<NetView[]>("nets");
      if (active && id === latest) setNets(next);
    };
    const stop = listen<boolean>("engine-changed", (event) => {
      if (event.payload) void read();
    });
    void stop.then(read);
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten());
    };
  }, []);
  return nets;
}

/** One session's history, kept current, and whether it's been read yet, which tells a session
 * with no history from one still loading. Remount for another session. */
export function useSessionEvents(session: SessionRef): { events: SessionEvent[]; loaded: boolean } {
  const { machine_id, session_id } = session;
  const [events, setEvents] = useState<SessionEvent[]>([]);
  const [loaded, setLoaded] = useState(false);
  useEffect(() => {
    const session = { machine_id, session_id };
    let active = true;
    let last = 0;
    const read = async () => {
      const fresh = await invoke<SessionEvent[]>("events_after", { session, afterSeq: last });
      // Two reads can overlap, so keep only what's still new.
      const next = fresh.filter((event) => event.seq > last);
      if (!active || next.length === 0) return;
      last = next[next.length - 1].seq;
      setEvents((previous) => [...previous, ...next]);
    };
    const stop = listen("engine-changed", () => void read());
    void stop.then(async () => {
      await invoke("open_session", { session });
      await read();
      if (active) setLoaded(true);
    });
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten());
    };
  }, [machine_id, session_id]);
  return { events, loaded };
}
