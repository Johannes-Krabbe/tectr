import assert from "node:assert/strict";
import { test } from "node:test";
import type {
  ArchiveRisk,
  BackgroundTask,
  Conversation,
  DaemonState,
  Device,
  Provider,
  ProviderModel,
  Session,
  SessionEvent,
  Topic,
  Workspace,
} from "./engine";
import {
  changedOption,
  defaultMode,
  settingsLabel,
  startingSettings,
  usageNote,
  cloneProgress,
  awakeUntil,
  parseDuration,
  timeLeft,
  archiveLosses,
  archiveSummary,
  conversationsFor,
  deviceNotice,
  folderName,
  effortForModel,
  keepsAwake,
  moveChoices,
  sessionState,
  runningIn,
  topicState,
  topicWorktree,
  unreadToggle,
  withKeepAwakeToggled,
  workspaceState,
  tabsOf,
  tabLabel,
  foldTranscript,
  planOf,
  subagentsOf,
  suggestionOf,
  usageOf,
  todoSummary,
  taskName,
  taskState,
  subagentRunning,
  nextMode,
} from "./model.ts";

const smart: ProviderModel = {
  id: "smart",
  name: "Smart",
  efforts: [
    { id: "low", name: "Low" },
    { id: "high", name: "High" },
  ],
};
const cheap: ProviderModel = { id: "cheap", name: "Cheap", efforts: [] };
const provider = {
  agent: "fake",
  name: "Fake",
  modes: ["auto"],
  models: [smart, cheap],
  default_model: "smart",
  default_effort: "low",
} as Provider;

test("switching model keeps the effort if the new model has it", () => {
  assert.equal(effortForModel(provider, smart, "high"), "high");
});

test("an effort the new model lacks becomes its default", () => {
  assert.equal(effortForModel(provider, smart, "extreme"), "low");
  assert.equal(effortForModel(provider, smart, null), "low");
});

test("a model without efforts has no effort", () => {
  assert.equal(effortForModel(provider, cheap, "high"), null);
});

test("a new agent starts on the provider's default model, effort and mode", () => {
  assert.deepEqual(startingSettings(provider), { mode: "auto", model: "smart", effort: "low" });
  assert.deepEqual(startingSettings({ ...provider, default_model: null, models: [cheap] }), {
    mode: "auto",
    model: "cheap",
    effort: null,
  });
  assert.deepEqual(startingSettings({ ...provider, models: [] }), {
    mode: "auto",
    model: null,
    effort: null,
  });
  assert.equal(startingSettings({ ...provider, modes: [] }), undefined);
});

const repo = { id: "repo", path: "/repo", branch: "main" };
const first = { id: "first", path: "/data/first", branch: "tectr/first" };
const second = { id: "second", path: "/data/second", branch: "part-2" };
const inFolder = (worktree_id: string, worktrees: Topic["worktrees"]): Topic => ({
  id: "t",
  name: "Topic",
  worktree_id,
  worktrees,
  sessions: [],
});

test("a topic works in the folder it points at, not its first", () => {
  assert.equal(topicWorktree(inFolder("second", [first, second])), second);
  assert.equal(topicWorktree(inFolder("gone", [first])), undefined);
});

test("a topic can move to a new worktree, the repo, or a worktree it left", () => {
  const targets = (topic: Topic) =>
    moveChoices(topic, "/repo").map((choice) => [choice.label, choice.target]);
  assert.deepEqual(targets(inFolder("repo", [repo])), [
    ["A new worktree", { kind: "new_worktree" }],
  ]);
  assert.deepEqual(targets(inFolder("second", [repo, first, second])), [
    ["A new worktree", { kind: "new_worktree" }],
    ["The repo", { kind: "root" }],
    ["tectr/first", { kind: "worktree", worktree_id: "first" }],
  ]);
  assert.equal(moveChoices(inFolder("second", [second]), "/repo")[0].detail, "From part-2");
});

test("archiving says what it stops and exactly what it loses", () => {
  const nothing: ArchiveRisk = { running: 1, worktrees: [] };
  assert.deepEqual(archiveLosses(nothing), []);
  assert.equal(archiveSummary(nothing), "Stops 1 running agent. Its tabs come back when it's restored.");
  const risk: ArchiveRisk = {
    running: 0,
    worktrees: [
      { path: "/data/first", branch: "tectr/first", uncommitted: 3, unpushed: 1 },
      { path: "/data/second", branch: "tectr/second", uncommitted: 0, unpushed: 2 },
    ],
  };
  assert.deepEqual(archiveLosses(risk), [
    "3 uncommitted files in /data/first",
    "1 commit on tectr/first that no other branch or remote has",
    "2 commits on tectr/second that no other branch or remote has",
  ]);
  assert.equal(archiveSummary(risk), "Its worktree has work that would be lost.");
});

const tab = (id: string, status: Session["status"], unread = false): Session => ({
  id,
  agent: "claude",
  mode: "auto",
  model: null,
  status,
  title: null,
  unread,
});
const topicWith = (...sessions: Session[]): Topic => ({
  id: "t",
  name: "Topic",
  worktree_id: "wt",
  worktrees: [],
  sessions,
});

test("a finished tab is green until it's read, even after its agent stops", () => {
  assert.equal(sessionState(tab("s", "done", true), true), "done");
  assert.equal(sessionState(tab("s", "done"), true), "read");
  assert.equal(sessionState(tab("s", "stopped", true), true), "done");
  assert.equal(sessionState(tab("s", "stopped"), true), "idle");
  assert.equal(sessionState(tab("s", "done", true), false), "stale");
});

test("something to read outranks an agent still working, but not one asking", () => {
  const working = tab("a", "working");
  const unread = tab("b", "done", true);
  assert.equal(topicState(topicWith(working, unread), true), "done");
  assert.equal(topicState(topicWith(working, tab("b", "done")), true), "working");
  assert.equal(topicState(topicWith(unread, tab("c", "waiting_for_you")), true), "waiting");
});

test("a workspace says its most urgent topic state and how many topics share it", () => {
  const workspace = (...topics: Topic[]): Workspace => ({ id: "w", name: "w", path: "/w", topics });
  const waiting = topicWith(tab("a", "waiting_for_you"));
  const working = topicWith(tab("b", "working"));
  assert.deepEqual(workspaceState(workspace(working, waiting, waiting), true), {
    state: "waiting",
    count: 2,
  });
  assert.deepEqual(workspaceState(workspace(), true), { state: "idle", count: 0 });
  assert.equal(workspaceState(workspace(working), false).state, "stale");
});

test("closing a workspace stops what's starting, working or waiting", () => {
  const topics = [
    topicWith(tab("a", "starting"), tab("b", "working"), tab("c", "done", true)),
    topicWith(tab("d", "waiting_for_you"), tab("e", "stopped")),
  ];
  assert.equal(runningIn({ id: "w", name: "w", path: "/w", topics }), 3);
});

test("toggling reads every unread tab, or else marks the finished ones unread", () => {
  const read = unreadToggle(topicWith(tab("a", "done", true), tab("b", "done"), tab("c", "working")));
  assert.equal(read.unread, false);
  assert.deepEqual(read.sessions.map((s) => s.id), ["a"]);
  const unread = unreadToggle(topicWith(tab("a", "done"), tab("b", "ready"), tab("c", "done")));
  assert.equal(unread.unread, true);
  assert.deepEqual(unread.sessions.map((s) => s.id), ["a", "c"]);
});

test("keeping awake is on until turned off, and toggling it keeps the other settings", () => {
  const state = (settings?: DaemonState["settings"]): DaemonState => ({
    machine: { id: "m", name: "m" },
    workspaces: [],
    approvals: [],
    settings,
  });
  assert.equal(keepsAwake(state()), true);
  assert.deepEqual(withKeepAwakeToggled(state()), { keep_awake: false });
  assert.equal(keepsAwake(state({ keep_awake: false })), false);
  assert.deepEqual(withKeepAwakeToggled(state({ keep_awake: false })), { keep_awake: true });
});

test("agents and terminals share one row of tabs, in the order they were opened", () => {
  const session = (id: string, opened_at_ms?: number): Session => ({
    id,
    agent: "claude",
    mode: "auto",
    model: null,
    status: "done",
    title: null,
    opened_at_ms,
  });
  const topic: Topic = {
    id: "t",
    name: "t",
    worktree_id: "w",
    worktrees: [],
    sessions: [session("old"), session("agent", 300)],
    terminals: [
      { id: "shell", status: "running", opened_at_ms: 200 },
      { id: "vim", title: "vim", status: "stopped", opened_at_ms: 400 },
    ],
  };
  const tabs = tabsOf(topic);
  assert.deepEqual(
    tabs.map((tab) => tab.id),
    ["old", "shell", "agent", "vim"],
  );
  assert.deepEqual(tabs.map(tabLabel), ["claude", "Terminal", "claude", "vim"]);
  // A session's background tasks follow its tab, since its agent opened them.
  const dev: BackgroundTask = { id: "b1", kind: "shell", description: "Dev server", status: "running" };
  const withTasks = tabsOf(topic, { old: [dev] });
  assert.deepEqual(
    withTasks.map((tab) => tab.id),
    ["old", "b1", "shell", "agent", "vim"],
  );
  assert.equal(tabLabel(withTasks[1]), "Dev server");
  assert.deepEqual(withTasks[1].kind === "task" && withTasks[1].sessionId, "old");
});

test("conversations from the topic's workspace and folders come first, each part newest first", () => {
  const conversation = (id: string, cwd: string): Conversation => ({
    agent: "claude",
    id,
    title: id,
    cwd,
    updated_at_ms: 0,
  });
  const topic: Topic = {
    id: "t",
    name: "T",
    worktree_id: "w2",
    worktrees: [
      { id: "w1", path: "/repo", branch: "main" },
      { id: "w2", path: "/trees/t-1", branch: "tectr/t-1" },
    ],
    sessions: [],
  };
  const workspace: Workspace = { id: "ws", name: "repo", path: "/repo", topics: [topic] };
  const listed = [
    conversation("elsewhere", "/other"),
    conversation("sibling", "/repository"),
    conversation("worktree", "/trees/t-1"),
    conversation("older-elsewhere", "/other"),
    conversation("inside", "/repo/apps/api"),
  ];
  assert.deepEqual(
    conversationsFor(listed, workspace, topic).map((c) => c.id),
    ["worktree", "inside", "elsewhere", "sibling", "older-elsewhere"],
  );
  assert.equal(folderName("/Users/me/repo/"), "repo");
});

function deviceWith(connection: Device["connection"], named = true): Device {
  const state: DaemonState | null = named
    ? { machine: { id: "m1", name: "Laptop" }, workspaces: [], approvals: [] }
    : null;
  return { url: "net://abc", net: "n1", connection, state, last_seen_ms: null };
}

test("a device that answers has nothing to say", () => {
  assert.equal(deviceNotice(deviceWith({ state: "online", stalled: false }), false), null);
});

test("a pane says what keeps its device from answering, worst first", () => {
  const text = (connection: Device["connection"], waiting = false) =>
    deviceNotice(deviceWith(connection), waiting)?.text;
  assert.equal(text({ state: "online", stalled: false }, true), "Waiting for Laptop");
  assert.equal(text({ state: "online", stalled: true }, true), "Laptop isn't responding");
  assert.equal(text({ state: "offline", reason: "gone" }, true), "Laptop is offline");
  assert.equal(text({ state: "asleep" }, true), "Laptop is asleep");
  assert.equal(text({ state: "not_on_tailnet", tailnet: "t.ts.net" }), "Laptop is on another tailnet");
  assert.equal(text({ state: "incompatible", daemon_min: 7, daemon_max: 8 }), "Laptop needs an update");
});

test("reconnecting is offered only for a device that isn't connected", () => {
  const offers = (connection: Device["connection"]) =>
    deviceNotice(deviceWith(connection), true)?.reconnect;
  assert.equal(offers({ state: "offline", reason: "gone" }), true);
  assert.equal(offers({ state: "asleep" }), true);
  assert.equal(offers({ state: "not_on_tailnet", tailnet: "t.ts.net" }), true);
  assert.equal(offers({ state: "incompatible", daemon_min: 7, daemon_max: 8 }), true);
  assert.equal(offers({ state: "online", stalled: true }), false);
  assert.equal(offers({ state: "online", stalled: false }), false);
});

test("an offline device's notice carries why, and one never reached goes by its address", () => {
  const notice = deviceNotice(deviceWith({ state: "offline", reason: "the device stopped answering" }, false), false);
  assert.equal(notice?.text, "net://abc is offline");
  assert.equal(notice?.detail, "the device stopped answering");
});

test("a keep-awake time is typed the way the suggestions are written", () => {
  assert.equal(parseDuration("2h"), 7_200);
  assert.equal(parseDuration(" 90m "), 5_400);
  assert.equal(parseDuration("1h30m"), 5_400);
  assert.equal(parseDuration("1h 30m"), 5_400);
  assert.equal(parseDuration("1.5h"), 5_400);
  assert.equal(parseDuration("1d"), 86_400);
  assert.equal(parseDuration("3"), 10_800, "a bare number is hours, like the suggestions");
  assert.equal(parseDuration("2H"), 7_200);
  for (const refused of ["", "0", "0h", "h", "2 hours", "-1h", "8d", "1h30"]) {
    assert.equal(parseDuration(refused), null, refused);
  }
});

test("what's left of keeping awake rounds up and drops empty units", () => {
  assert.equal(timeLeft(4_240 * 60_000), "2d 22h 40m");
  assert.equal(timeLeft(100 * 60_000), "1h 40m");
  assert.equal(timeLeft(2 * 3_600_000), "2h");
  assert.equal(timeLeft(61 * 60_000), "1h 1m");
  assert.equal(timeLeft(1_000), "1m");
  const state: DaemonState = {
    machine: { id: "m", name: "m" },
    workspaces: [],
    approvals: [],
    awake_until_ms: 5_000,
  };
  assert.equal(awakeUntil(state, 4_000), 5_000);
  assert.equal(awakeUntil(state, 5_000), null, "a time that has passed is over before the daemon says so");
  assert.equal(awakeUntil({ ...state, awake_until_ms: undefined }, 0), null);
});

test("a clone says what git is doing and how far along, or that it failed", () => {
  const clone = { name: "tectr", path: "/home/me/tectr", url: "https://github.com/me/tectr.git" };
  assert.deepEqual(cloneProgress(clone), { text: "Cloning", failed: false });
  assert.deepEqual(cloneProgress({ ...clone, phase: "Receiving objects", percent: 42 }), {
    text: "Receiving 42%",
    failed: false,
  });
  assert.deepEqual(cloneProgress({ ...clone, phase: "Receiving objects", percent: 42, error: "no" }), {
    text: "Failed",
    failed: true,
  });
});

test("subagents get their own transcripts, and the agent's own leaves them out", () => {
  const at = (seq: number, kind: SessionEvent["kind"], subagent?: string): SessionEvent => ({
    seq,
    at_ms: seq,
    kind,
    ...(subagent !== undefined && { subagent }),
  });
  const events: SessionEvent[] = [
    at(1, { event: "user_prompt", text: "go" }),
    at(2, { event: "subagent", id: "c", title: "Explore", status: "working" }),
    at(3, { event: "session_message", id: "m", to: "c", text: "look" }, "c"),
    at(4, { event: "agent_message", text: "found" }, "c"),
    at(5, { event: "subagent", id: "c", status: "done" }),
    at(6, { event: "agent_message", text: "done" }),
  ];
  const own = foldTranscript(events);
  assert.deepEqual(
    own.map((item) => item.kind),
    ["prompt", "activity", "message"],
  );
  const activity = own[1];
  assert.ok(activity.kind === "activity");
  assert.deepEqual(activity.steps, [{ kind: "subagent", key: 2, id: "c" }]);
  const child = foldTranscript(events, "c");
  assert.deepEqual(
    child.map((item) => (item.kind === "prompt" || item.kind === "message" ? item.text : item.kind)),
    ["look", "found"],
  );
  assert.deepEqual(subagentsOf(events).get("c"), { id: "c", title: "Explore", status: "done", startedMs: 2 });
  assert.equal(subagentRunning(subagentsOf(events.slice(0, 3)).get("c")), true);
  assert.equal(subagentRunning(subagentsOf(events).get("c")), false);
});

test("subagents that come back between messages get a line, which keeps the messages apart", () => {
  const at = (seq: number, kind: SessionEvent["kind"]): SessionEvent => ({ seq, at_ms: seq * 1000, kind });
  const events: SessionEvent[] = [
    at(1, { event: "user_prompt", text: "go" }),
    at(2, { event: "subagent", id: "a", title: "One", status: "working" }),
    at(3, { event: "subagent", id: "b", title: "Two", status: "working" }),
    at(4, { event: "agent_message", text: "started." }),
    at(6, { event: "subagent", id: "a", status: "done" }),
    at(7, { event: "subagent", id: "b", status: "done" }),
    // A repeated report isn't another return.
    at(8, { event: "subagent", id: "b", status: "done" }),
    at(9, { event: "agent_message", text: "Both are back." }),
  ];
  const items = foldTranscript(events);
  assert.deepEqual(
    items.map((item) => item.kind),
    ["prompt", "activity", "message", "subagents_back", "message"],
  );
  assert.deepEqual(items[3].kind === "subagents_back" && items[3].back, [
    { id: "a", tookMs: 4000 },
    { id: "b", tookMs: 4000 },
  ]);
  assert.equal(items[4].kind === "message" && items[4].text, "Both are back.");
});

test("questions, plans, compaction, notices and commands fold into the transcript", () => {
  const events: SessionEvent[] = [
    { seq: 1, at_ms: 1, kind: { event: "question_asked", question: {
      id: "q", session_id: "s", message: "Cache?",
      fields: [{ key: "a", kind: { type: "choice", options: [{ value: "r", label: "Redis" }] } }],
    } } },
    { seq: 2, at_ms: 5, kind: { event: "question_answered", question_id: "q", answer: { action: "accept", values: { a: "r" } } } },
    { seq: 3, at_ms: 6, kind: { event: "plan_document", id: "p", text: "one" } },
    { seq: 4, at_ms: 7, kind: { event: "compaction", id: "c", status: "in_progress" } },
    { seq: 5, at_ms: 8, kind: { event: "plan_document", id: "p", text: "two" } },
    { seq: 6, at_ms: 9, kind: { event: "compaction", id: "c", status: "completed", summary: "sum" } },
    { seq: 7, at_ms: 10, kind: { event: "notice", severity: "warning", title: "Retrying", description: "Busy" } },
    { seq: 8, at_ms: 11, kind: { event: "shell", command: "ls", output: "a\n", exit_code: 0 } },
  ];
  const items = foldTranscript(events);
  assert.equal(items.length, 5);
  const [activity, plan, compaction, notice, shell] = items;
  assert.ok(activity.kind === "activity");
  assert.deepEqual(activity.steps, [{ kind: "note", key: 2, text: "Question: Cache? Redis" }]);
  assert.equal(activity.waitedMs, 4);
  assert.deepEqual(plan, { kind: "plan", key: 3, text: "two" });
  assert.deepEqual(compaction, { kind: "compaction", key: 4, status: "completed", summary: "sum", error: undefined });
  assert.deepEqual(notice, { kind: "note", key: 7, text: "Retrying. Busy", failed: false });
  assert.deepEqual(shell, { kind: "shell", key: 8, command: "ls", output: "a\n", exitCode: 0 });
});

test("the latest plan, usage and suggestion are read from the events", () => {
  const events: SessionEvent[] = [
    { seq: 1, at_ms: 0, kind: { event: "plan", entries: [{ content: "a", status: "pending" }] } },
    { seq: 2, at_ms: 0, kind: { event: "plan", entries: [{ content: "b", status: "pending" }] }, subagent: "c" },
    { seq: 3, at_ms: 0, kind: { event: "usage", used: 50_000, size: 200_000 } },
    { seq: 6, at_ms: 0, kind: { event: "suggestion", text: "run tests" } },
  ];
  assert.deepEqual(planOf(events), [{ content: "a", status: "pending" }]);
  assert.deepEqual(usageOf(events), { percent: 25, used: 50_000, size: 200_000, cost: undefined });
  assert.equal(suggestionOf(events), "run tests");
  assert.equal(
    suggestionOf([...events, { seq: 7, at_ms: 0, kind: { event: "user_prompt", text: "x" } }]),
    null,
  );
  // Done todos are in the transcript, so only an unfinished list keeps the panel.
  assert.equal(todoSummary(planOf(events)), "0 of 1 todo done");
  assert.equal(todoSummary([{ content: "a", status: "completed" }]), null);
  assert.equal(todoSummary(null), null);
});

test("a background task reads by what it's for, or else what it runs", () => {
  const task: BackgroundTask = { id: "t", kind: "shell", description: "", status: "running" };
  assert.equal(taskName({ ...task, command: "sleep 10" }), "sleep 10");
  assert.equal(taskName({ ...task, description: "Dev server", command: "pnpm dev" }), "Dev server");
  assert.equal(taskName(task), "shell");
  assert.equal(taskState("running", true), "working");
  assert.equal(taskState("failed", true), "failed");
  assert.equal(taskState("running", false), "stale");
});

test("the mode key goes round the modes an agent offers", () => {
  assert.equal(nextMode(["manual", "auto", "plan"], "auto"), "manual");
  assert.equal(nextMode(["manual", "auto", "plan"], "plan"), "auto");
  assert.equal(nextMode(["auto"], "unknown"), "auto");
  assert.equal(nextMode([], "auto"), null);
});

test("a new agent starts in Auto where it has it, and in its first mode where it doesn't", () => {
  assert.equal(defaultMode(["manual", "auto", "yolo"]), "auto");
  assert.equal(defaultMode(["plan", "manual"]), "manual");
  assert.equal(defaultMode([]), undefined);
});

test("an agent option only reads out once it's on or away from its default", () => {
  const option = (name: string, value: string, names: string[]) => ({
    id: "x",
    name,
    value,
    choices: names.map((choice) => ({ value: choice.toLowerCase(), name: choice })),
  });
  // Claude lists On before Off.
  assert.equal(changedOption(option("Ultracode", "off", ["On", "Off"])), null);
  assert.equal(changedOption(option("Ultracode", "on", ["On", "Off"])), "Ultracode");
  assert.equal(changedOption(option("Agent", "default", ["Default", "reviewer"])), null);
  assert.equal(changedOption(option("Agent", "reviewer", ["Default", "reviewer", "writer"])), "reviewer");
  assert.equal(changedOption(option("Agent", "reviewer", ["Default", "reviewer"])), "reviewer");
});

test("the settings label is the model and effort, then only what changed", () => {
  assert.equal(settingsLabel({ model: "Haiku 5.5", effort: "Low", changed: [null, null] }), "Haiku 5.5 low");
  assert.equal(
    settingsLabel({ model: "Opus 5.5", effort: "High", changed: ["Ultracode", null] }),
    "Opus 5.5 high, Ultracode",
  );
  assert.equal(settingsLabel({ model: "Default model", changed: [] }), "Default model");
});

test("the usage note says how full the context is and what it cost", () => {
  assert.equal(usageNote({ percent: 4, used: 8200, size: 200000 }), "4% of context, 8k of 200k tokens");
  assert.equal(
    usageNote({ percent: 4, used: 8200, size: 200000, cost: "0.12 USD" }),
    "4% of context, 8k of 200k tokens, 0.12 USD so far",
  );
});
