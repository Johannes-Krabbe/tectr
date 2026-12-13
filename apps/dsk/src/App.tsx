import { lazy, Suspense, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { AgentPane } from "./AgentPane";
import { ClonePage } from "./ClonePage";
import { DevicePage } from "./DevicePage";
import {
  type AgentOption,
  type Approval,
  type Device,
  errorText,
  type PromptImage,
  type Provider,
  type Question,
  leaveNet,
  type NetMember,
  type NetView,
  reconnect,
  removeMember,
  request,
  type Session,
  type Topic,
  useDevices,
  useNets,
  useWaiting,
  type Workspace,
} from "./engine";
import { onSchemeChange, shownScheme } from "./appearance";
import { ConfigProblems } from "./ConfigProblems";
import { startCopyFromMenu, startShownCopy } from "./copyMode";
import {
  act,
  type ActionId,
  bindCount,
  diffDefaultScope,
  handles,
  keysLabel,
  onConfigReload,
  openConfig,
  runBind,
  sendEvent,
  showsSteps,
  titled,
  toggleSteps,
  useSettings,
} from "./keybinds";
import {
  focusPane,
  focusSidebar,
  inPane,
  inSidebar,
  overlayOpen,
  pointedRow,
  pressAdd,
  subscribeFocus,
} from "./keys";
import {
  allTopics,
  connectionProblem,
  deviceNotice,
  isOnline,
  runningIn,
  type MoveChoice,
  moveChoices,
  sessionLabel,
  sessionState,
  taskState,
  tabLabel,
  tabsOf,
  type TopicEntry,
  topicWorktree,
  unreadToggle,
} from "./model";
import {
  awaitingStartedTab,
  chooseTab,
  closeNewTab,
  goTo,
  landingAfterArchiving,
  loadNavigation,
  type Navigation,
  NEW_TAB,
  openNewTab,
  saveNavigation,
  shownTab,
  topicTabs,
  type View,
} from "./navigation";
import {
  appItems,
  deviceItems,
  type Runnable,
  topicItems,
  withRuns,
  workspaceItems,
} from "./menus";
import { useSidebarOrder } from "./useSidebarOrder";
import { DiffPane, forgetDiffView } from "./DiffPane";
import { TaskPane } from "./TaskPane";
import { NEW_TAB_STATE, NewTab, type NewTabState, startAgent, type TabChoice } from "./NewTab";
import { NewTopic } from "./NewTopic";
import { isLoopback } from "./pathInput";
import { Sheets, type SheetRequest } from "./Sheets";
import { Sidebar } from "./Sidebar";
import { Icon } from "./ui/Icon";
import { MenuButton, type MenuGroups, type MenuItem } from "./ui/Menu";
import { Toasts } from "./ui/Toasts";
import { StatusIcon } from "./ui/StatusIcon";
import { WorkspacePage } from "./WorkspacePage";

/** One for every session without draft images, so a pane's images stay the same object. */
const NO_IMAGES: PromptImage[] = [];
const NO_OPTIONS: AgentOption[] = [];
// xterm.js is most of the app's code, so it loads when the first terminal is shown rather than
// with the app.
const loadTerminalPane = () => import("./TerminalPane");
const TerminalPane = lazy(() =>
  loadTerminalPane().then((module) => ({ default: module.TerminalPane })),
);
/** Loaded soon after starting, out of the way of the first paint, so a terminal opens at once. */
const PRELOAD_TERMINAL_MS = 2000;
/** How long a started tab is waited for before going to it anyway. */
const ARRIVAL_WAIT_MS = 2000;

const TAB_ACTIONS: ActionId[] = [
  "global.tab_1",
  "global.tab_2",
  "global.tab_3",
  "global.tab_4",
  "global.tab_5",
  "global.tab_6",
  "global.tab_7",
  "global.tab_8",
  "global.tab_9",
];

/** A topic on its way out, and where the keyboard was when it left. */
interface Leaving {
  machineId: string;
  workspace: Workspace;
  topic: Topic;
  fromSidebar: boolean;
}

/** Something an agent is waiting on: a permission request or a question. */
interface RequestItem {
  sessionId: string;
  approval?: Approval;
  question?: Question;
  machineId: string;
  entry: TopicEntry | undefined;
}

/** How long a finished tab stays unread while you look at it, so you see it land. */
const READ_AFTER_MS = 1000;

/** Whether this window is the one in front. Nothing gets read while it isn't. */
function useWindowFocused(): boolean {
  const [focused, setFocused] = useState(() => document.hasFocus());
  useEffect(() => {
    const update = () => setFocused(document.hasFocus());
    window.addEventListener("focus", update);
    window.addEventListener("blur", update);
    return () => {
      window.removeEventListener("focus", update);
      window.removeEventListener("blur", update);
    };
  }, []);
  return focused;
}

const isActive = (session: Session) =>
  session.status === "starting" ||
  session.status === "working" ||
  session.status === "waiting_for_you";

export function App() {
  const order = useSidebarOrder(useDevices());
  const { devices } = order;
  const nets = useNets();
  // Rendering again when the settings change is what updates every key shown below.
  const settings = useSettings();
  // What exists comes from the daemon, so every client sees the same. What this client is
  // looking at is its own, and the rest is about this keyboard and this moment.
  const [navigation, setNavigation] = useState<Navigation>(loadNavigation);
  // Whether the new topic screen makes a topic in the repo root rather than a new worktree.
  const [newTopicAtRoot, setNewTopicAtRoot] = useState(true);
  // Each topic's new tab, kept while you look elsewhere. Topic ID to state.
  const [newTabStates, setNewTabStates] = useState<Record<string, NewTabState>>({});
  const [sheet, setSheet] = useState<SheetRequest | null>(null);
  // The tab just started here, which is chosen before the daemon's news of it arrives.
  const [startedHere, setStartedHere] = useState<string | null>(null);
  // The last agent started here without a prompt, which has no history to wait for.
  const [newAgent, setNewAgent] = useState<string | null>(null);
  // A tab or topic started here that the daemon has answered for but this client hasn't heard
  // of yet, with what to do once it has. See `whenArrived`.
  const arriving = useRef<{
    machineId: string;
    topicId: string;
    tabId: string | null;
    view: View | null;
    show: () => void;
    since: number;
  } | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Where the keyboard goes once the screen it was waiting for has rendered.
  const focusWhenShown = useRef<(() => void) | null>(null);
  // The tabs each topic last showed, which says where to go when the shown one is closed.
  const seenTabs = useRef<Record<string, string[]>>({});
  // Tabs marked unread here, which looking at them doesn't read until you've looked away.
  const [keptUnread, setKeptUnread] = useState<string[]>([]);
  const focused = useWindowFocused();
  const onSidebar = useSyncExternalStore(subscribeFocus, inSidebar);

  const { view } = navigation;
  // What's shown right now, for a clone that finishes long after the click that started it.
  const viewNow = useRef(view);
  viewNow.current = view;
  const devicesNow = useRef(devices);
  devicesNow.current = devices;

  const topics = allTopics(devices);
  const entry =
    view?.kind === "topic"
      ? topics.find((t) => t.machineId === view.machineId && t.topic.id === view.topicId)
      : undefined;
  const pageDevice =
    view?.kind === "workspace" || view?.kind === "device" || view?.kind === "clone"
      ? devices.find((d) => d.state?.machine.id === view.machineId)
      : undefined;
  const pageWorkspace =
    view?.kind === "workspace"
      ? pageDevice?.state?.workspaces.find((w) => w.id === view.workspaceId)
      : undefined;
  const sessions = entry?.topic.sessions ?? [];
  const tabs = entry ? tabsOf(entry.topic, entry.device.state?.session_tasks) : [];
  const tabIds = entry
    ? topicTabs(
        navigation,
        entry.topic.id,
        tabs.map((tab) => tab.id),
      )
    : [];
  const chosenTab = entry && navigation.tabs[entry.topic.id];
  const shownTabId = shownTab(
    tabIds,
    chosenTab,
    entry ? (seenTabs.current[entry.topic.id] ?? []) : [],
  );
  const session = sessions.find((s) => s.id === shownTabId);
  const shownTerminal = entry?.topic.terminals?.find((t) => t.id === shownTabId);
  const shownDiff = entry?.topic.diffs?.find((d) => d.id === shownTabId);
  const shownTask = tabs.find((tab) => tab.kind === "task" && tab.id === shownTabId);
  const taskOwner =
    shownTask?.kind === "task" ? sessions.find((s) => s.id === shownTask.sessionId) : undefined;
  const onNewTab = entry !== undefined && shownTabId === NEW_TAB;
  const shownKey = JSON.stringify([view, shownTabId]);

  useEffect(() => {
    if (awaitingStartedTab(startedHere, chosenTab, shownTabId)) return;
    const focus = focusWhenShown.current;
    focusWhenShown.current = null;
    focus?.();
  }, [shownKey]);

  useEffect(() => saveNavigation(navigation), [navigation]);

  useEffect(() => {
    const timer = setTimeout(() => void loadTerminalPane(), PRELOAD_TERMINAL_MS);
    return () => clearTimeout(timer);
  }, []);

  useEffect(() => setKeptUnread([]), [shownKey]);

  // Being in a finished tab reads it, on every client. Passing over its topic in the sidebar
  // shows it too, but doesn't count: it stays green until the keyboard is in the pane.
  const readable =
    entry &&
    session?.unread &&
    focused &&
    !onSidebar &&
    isOnline(entry.device) &&
    !keptUnread.includes(session.id);
  const readMachine = readable ? entry.machineId : null;
  const readSession = readMachine ? session?.id : undefined;
  useEffect(() => {
    if (!readMachine || !readSession) return;
    const read = () =>
      request(readMachine, { command: "set_unread", session_id: readSession, unread: false })
        // Nothing to tell anyone: it's tried again the next time the tab is shown.
        .catch(() => {});
    const timer = setTimeout(read, READ_AFTER_MS);
    return () => clearTimeout(timer);
  }, [readMachine, readSession]);

  useEffect(() => {
    if (!entry) return;
    seenTabs.current[entry.topic.id] = tabIds;
    // A tab just started here is chosen before the daemon's news of it has arrived.
    if (chosenTab === startedHere && chosenTab && !tabIds.includes(chosenTab)) return;
    // Anything else is fixed in place, so another client's new tab doesn't take over.
    if (!shownTabId || shownTabId === chosenTab) return;
    setNavigation((current) => chooseTab(current, entry.topic.id, shownTabId));
    // Another client closed the tab this one was in, which took the keyboard with it.
    if (chosenTab && document.activeElement === document.body) focusPane();
  });

  // Requests on an offline device can't be answered, so they wait until it's back.
  const requests: RequestItem[] = devices.filter(isOnline).flatMap((device) => {
    const machineId = device.state!.machine.id;
    const entryOf = (sessionId: string) =>
      topics.find(
        (t) => t.machineId === machineId && t.topic.sessions.some((s) => s.id === sessionId),
      );
    return [
      ...(device.state?.approvals ?? []).map((approval) => ({
        sessionId: approval.session_id,
        approval,
        machineId,
        entry: entryOf(approval.session_id),
      })),
      ...(device.state?.questions ?? []).map((question) => ({
        sessionId: question.session_id,
        question,
        machineId,
        entry: entryOf(question.session_id),
      })),
    ];
  });

  const shownRequests = requests.filter(
    (item) => item.machineId === entry?.machineId && item.sessionId === session?.id,
  );
  const approvals = shownRequests.flatMap((item) => (item.approval ? [item.approval] : []));
  const questions = shownRequests.flatMap((item) => (item.question ? [item.question] : []));

  const reportFailure = (reason: unknown) => setError(errorText(reason));

  /** Tries the devices that are away now, rather than whenever their next attempt is due. */
  const reconnectNow = () => void reconnect().catch(reportFailure);

  const show = (next: View | null) => {
    const workspaceId =
      next?.kind === "topic"
        ? topics.find((t) => t.machineId === next.machineId && t.topic.id === next.topicId)
            ?.workspace.id
        : undefined;
    setNavigation((current) => goTo(current, next, workspaceId));
  };

  /** Runs `focus` now if nothing on screen is changing, or else once the change arrives. */
  const focusOnceShown = (changing: boolean, focus: () => void) => {
    if (changing) focusWhenShown.current = focus;
    else focus();
  };

  const isShown = (other: View | null) => JSON.stringify(other) === JSON.stringify(view);

  /** Shows a view while the keyboard stays where it is. */
  const preview = (next: View | null) => {
    setStartedHere(null);
    setError(null);
    show(next);
  };

  const open = (next: View | null) => {
    preview(next);
    focusOnceShown(!isShown(next), focusPane);
  };

  const selectTab = (topicId: string, tabId: string) => {
    setStartedHere(null);
    setNavigation((current) => chooseTab(current, topicId, tabId));
    focusOnceShown(tabId !== shownTabId, focusPane);
  };

  /** Shows a tab this client just asked the daemon for, which may not be in the list yet. */
  const selectStartedTab = (topicId: string, tabId: string) => {
    selectTab(topicId, tabId);
    setStartedHere(tabId);
  };

  const openRequest = (item: RequestItem) => {
    if (!item.entry) return;
    preview({ kind: "topic", machineId: item.machineId, topicId: item.entry.topic.id });
    selectTab(item.entry.topic.id, item.sessionId);
  };

  const addWorkspaceOn = (device: Device) => {
    if (!device.state) return;
    const { id, name } = device.state.machine;
    setSheet({ kind: "workspace", machineId: id, deviceName: name, local: isLoopback(device.url) });
  };

  // This machine's daemon, reached over loopback. It's in one net at most, which its clients
  // share.
  const localDevice = devices.find((d) => isLoopback(d.url) && isOnline(d));
  const localState = localDevice?.state;

  /** A daemon of the net that's online, this machine's first, to show a code or sign a change. */
  const onlineIn = (net: NetView): Device | undefined =>
    net.machine && localDevice
      ? localDevice
      : devices.find((d) => d.net === net.id && isOnline(d) && d.state !== null);

  const addDeviceTo = async (device: Device) => {
    if (!device.state || !isOnline(device)) return;
    const { id, name } = device.state.machine;
    const output = await request(id, { command: "start_adding_device" });
    if (output.output !== "join_code") return;
    setSheet({
      kind: "add_device",
      machineId: id,
      deviceName: name,
      code: output.code,
      expiresAtMs: output.expires_at_ms,
    });
  };

  const removeFromNet = (net: NetView, member: NetMember) => {
    const self = member.key === net.key;
    const daemon = onlineIn(net);
    const where = self ? "Leave the net" : `Remove ${member.name} from the net`;
    const hint = self
      ? "This device stops reaching the net's daemons, and comes back only by joining again."
      : "It's disconnected, and comes back only by joining again.";
    // A net this app joined by itself is left here, telling the net if it can.
    if (self && !net.machine) {
      setSheet({ kind: "confirm_action", where, hint, action: "Leave", run: () => leaveNet(net.id) });
      return;
    }
    if (net.machine && localDevice?.state) {
      setSheet({
        kind: "confirm",
        machineId: localDevice.state.machine.id,
        where,
        hint,
        action: self ? "Leave" : "Remove",
        command: { command: "remove_net_member", key: member.key },
      });
      return;
    }
    if (!daemon) {
      setError("None of the net's devices is online");
      return;
    }
    setSheet({
      kind: "confirm_action",
      where,
      hint,
      action: "Remove",
      run: () => removeMember(net.id, member.key),
    });
  };

  /** A device's settings, agents and MCP servers are on its page. */
  const openDevicePage = (machineId: string) => open({ kind: "device", machineId });

  const createNet = localState && !localState.net
    ? () => void request(localState.machine.id, { command: "create_net" }).catch(reportFailure)
    : undefined;
  const joinNet = localState?.net
    ? undefined
    : () => setSheet({ kind: "join_net", machineId: localState?.machine.id });

  const createTopicIn = (device: Device, workspace: Workspace) => {
    if (!device.state) return;
    open({ kind: "new_topic", machineId: device.state.machine.id, workspaceId: workspace.id });
  };

  /** Where the empty window's button adds a workspace: the first device that can take one. */
  const firstOnline = devices.find(isOnline);

  /** Runs `show` once the daemon's news of the topic, and of the tab when one is named, has
   * reached this client. The daemon answers first, so going there straight away would show what
   * was there before for a moment: the topic's other tab, or none at all. The screen it was
   * started from stays until then, and nothing happens if it's been left meanwhile. */
  const whenArrived = (machineId: string, topicId: string, tabId: string | null, show: () => void) => {
    arriving.current = { machineId, topicId, tabId, view: viewNow.current, show, since: Date.now() };
    checkArrived();
  };

  const checkArrived = () => {
    const waiting = arriving.current;
    if (!waiting) return;
    const target = allTopics(devicesNow.current).find(
      (t) => t.machineId === waiting.machineId && t.topic.id === waiting.topicId,
    );
    const there =
      target !== undefined &&
      (waiting.tabId === null ||
        tabsOf(target.topic, target.device.state?.session_tasks).some(
          (tab) => tab.id === waiting.tabId,
        ));
    // News that never comes shouldn't leave the screen stuck.
    if (!there && Date.now() - waiting.since < ARRIVAL_WAIT_MS) return;
    arriving.current = null;
    if (JSON.stringify(viewNow.current) === JSON.stringify(waiting.view)) waiting.show();
  };

  useEffect(checkArrived, [devices]);

  useEffect(() => {
    const timer = setInterval(checkArrived, ARRIVAL_WAIT_MS);
    return () => clearInterval(timer);
  }, []);

  const onTopicStarted = (machineId: string, topicId: string, tabId: string) =>
    whenArrived(machineId, topicId, tabId, () => {
      setNewTopicAtRoot(true);
      setNavigation((current) => chooseTab(current, topicId, tabId));
      open({ kind: "topic", machineId, topicId });
      setStartedHere(tabId);
      // Only a terminal or a diff otherwise, which no agent pane will ask about.
      setNewAgent(tabId);
    });

  /** The new topic's own new tab carries on to choosing the conversation. */
  const onTopicImport = (machineId: string, topicId: string) =>
    whenArrived(machineId, topicId, null, () => {
      setNewTopicAtRoot(true);
      setNewTabStates((current) => ({ ...current, [topicId]: { importing: true } }));
      setNavigation((current) => openNewTab(current, topicId));
      open({ kind: "topic", machineId, topicId });
    });

  /** The topic is there, with its new tab to try again from. */
  const onTopicStalled = (machineId: string, topicId: string, reason: string) => {
    setNewTopicAtRoot(true);
    open({ kind: "topic", machineId, topicId });
    setError(`The topic was created, but its first tab didn't open: ${reason}`);
  };

  const newTab = () => {
    if (!entry || !isOnline(entry.device)) return;
    const topicId = entry.topic.id;
    setStartedHere(null);
    setNavigation((current) => openNewTab(current, topicId));
    focusOnceShown(!onNewTab, focusPane);
  };

  const setNewTabState = (topicId: string, state: NewTabState) => {
    setNewTabStates((current) => ({ ...current, [topicId]: state }));
    // Choosing in a topic's only tab makes it one you opened, so an agent another client
    // starts there doesn't take it away mid-sentence.
    if (state.importing) {
      setNavigation((current) =>
        current.newTabs.includes(topicId) ? current : openNewTab(current, topicId),
      );
    }
  };

  const forgetNewTab = (topicId: string) =>
    setNewTabStates((current) => {
      const next = { ...current };
      delete next[topicId];
      return next;
    });

  /** The new tab gives way to what was started from it, once it's there to show. */
  const onTabStarted = (machineId: string, topicId: string, tabId: string, isAgent = false) =>
    whenArrived(machineId, topicId, tabId, () => {
      forgetNewTab(topicId);
      setStartedHere(tabId);
      if (isAgent) setNewAgent(tabId);
      setNavigation((current) => chooseTab(closeNewTab(current, topicId), topicId, tabId));
      focusOnceShown(true, focusPane);
    });

  /** Starts an agent with no prompt in the new tab's place, so its slash commands are listed
   * by the time the first message is typed. Without a provider, adding one comes first. */
  const startAgentHere = (provider: Provider | undefined) => {
    if (!entry || !isOnline(entry.device)) return;
    const { machineId, topic } = entry;
    if (!provider) {
      openDevicePage(machineId);
      return;
    }
    setError(null);
    startAgent(machineId, topic.id, provider)
      .then((sessionId) => onTabStarted(machineId, topic.id, sessionId, true))
      .catch(reportFailure);
  };

  const chooseInNewTab = (choice: TabChoice) => {
    // What was chosen is on its way, and the new tab stays until it's there.
    if (arriving.current) return;
    if (choice.kind === "agent") startAgentHere(choice.provider);
    else if (choice.kind === "terminal") openTerminal();
    else if (choice.kind === "diff") openDiff();
  };

  /** Starts a shell in the topic's folder. From the new tab it takes the new tab's place. The
   * size is a guess that the terminal corrects as soon as it's shown. */
  const openTerminal = () => {
    if (!entry || !isOnline(entry.device)) return;
    const { machineId, topic } = entry;
    const fromNewTab = onNewTab;
    setError(null);
    request(machineId, { command: "open_terminal", topic_id: topic.id, cols: 80, rows: 24 })
      .then((output) => {
        if (output.output !== "terminal") return;
        if (fromNewTab) {
          onTabStarted(machineId, topic.id, output.terminal.id);
        } else {
          selectStartedTab(topic.id, output.terminal.id);
        }
      })
      .catch(reportFailure);
  };

  /** Opens a diff of the topic's folder, which from the new tab takes the new tab's place. */
  const openDiff = () => {
    if (!entry || !isOnline(entry.device)) return;
    const { machineId, topic } = entry;
    const fromNewTab = onNewTab;
    setError(null);
    request(machineId, { command: "open_diff", topic_id: topic.id, scope: { kind: diffDefaultScope() } })
      .then((output) => {
        if (output.output !== "diff") return;
        if (fromNewTab) {
          onTabStarted(machineId, topic.id, output.diff.id);
        } else {
          selectStartedTab(topic.id, output.diff.id);
        }
      })
      .catch(reportFailure);
  };

  /** Carries on a conversation from another agent's files as a tab, in the new tab's place. */
  const importConversation = (agent: string, id: string) => {
    if (!entry || !isOnline(entry.device)) return;
    const { machineId, topic } = entry;
    setError(null);
    request(machineId, { command: "import_conversation", topic_id: topic.id, agent, id })
      .then((imported) => {
        if (imported.output === "session") onTabStarted(machineId, topic.id, imported.session.id);
      })
      .catch(reportFailure);
  };

  /** Opens the topic's new tab on its import page, where the conversation is chosen. */
  const openImport = (target: TopicEntry) => {
    if (!isOnline(target.device)) return;
    const topicId = target.topic.id;
    const already = target === entry && onNewTab;
    setNewTabStates((current) => ({
      ...current,
      [topicId]: { importing: true },
    }));
    preview({ kind: "topic", machineId: target.machineId, topicId });
    setNavigation((current) => openNewTab(current, topicId));
    focusOnceShown(!already, focusPane);
  };

  const interrupt = () => {
    if (entry && session && isActive(session)) {
      setError(null);
      request(entry.machineId, { command: "cancel_turn", session_id: session.id }).catch(
        reportFailure,
      );
    }
  };

  const moveTopic = (step: number) => {
    if (topics.length === 0) return;
    const index = topics.findIndex((t) => t === entry);
    const start = index === -1 && step < 0 ? 0 : index;
    const next = topics[(start + step + topics.length) % topics.length];
    open({ kind: "topic", machineId: next.machineId, topicId: next.topic.id });
  };

  const moveWorkspace = (step: number) => {
    const firsts = topics.filter(
      (t, index) => topics.findIndex((other) => other.workspace === t.workspace) === index,
    );
    const index = firsts.findIndex((t) => t.workspace === entry?.workspace);
    const first = firsts[(index + step + firsts.length) % firsts.length];
    const lastId = navigation.lastTopics[first.workspace.id];
    const next =
      topics.find((t) => t.workspace === first.workspace && t.topic.id === lastId) ?? first;
    open({ kind: "topic", machineId: next.machineId, topicId: next.topic.id });
  };

  const moveTab = (step: number) => {
    if (!entry || !shownTabId) return;
    const index = tabIds.indexOf(shownTabId);
    const next = tabIds[(index + step + tabIds.length) % tabIds.length];
    selectTab(entry.topic.id, next);
  };

  // A topic's only tab is its new tab, which stays because there's nothing else to show.
  const canCloseTab = (id: string | undefined) =>
    entry !== undefined &&
    id !== undefined &&
    (id === NEW_TAB ? tabs.length > 0 : isOnline(entry.device));

  /** Stops the agent and removes its tab, asking first if it's still running. A new tab
   * closes with what was typed in it. It's the shown tab unless another is named, which its
   * own close button does. */
  const closeTab = (id = shownTabId) => {
    if (!entry || !id || !canCloseTab(id)) return;
    const { machineId, topic } = entry;
    // Only closing the shown tab shows another one, which the keyboard then goes to.
    const shown = id === shownTabId;
    if (id === NEW_TAB) {
      forgetNewTab(topic.id);
      setNavigation((current) => closeNewTab(current, topic.id));
      if (shown) focusOnceShown(true, focusPane);
      return;
    }
    const closing = sessions.find((s) => s.id === id);
    if (closing && isActive(closing)) {
      setSheet({ kind: "close", machineId, session: closing });
      return;
    }
    setError(null);
    if (shown) focusWhenShown.current = focusPane;
    const isDiff = topic.diffs?.some((d) => d.id === id);
    if (isDiff) forgetDiffView(id);
    const task = tabs.find((tab) => tab.kind === "task" && tab.id === id);
    request(
      machineId,
      closing
        ? { command: "close_session", session_id: id }
        : task?.kind === "task"
          ? // It stops with its tab, as a terminal's shell does.
            { command: "close_task", session_id: task.sessionId, task_id: id }
          : isDiff
          ? { command: "close_diff", diff_id: id }
          : // Its shell ends with it, as closing a terminal window does.
            { command: "close_terminal", terminal_id: id },
    ).catch(reportFailure);
  };

  const setUnread = (machineId: string, changed: Session[], unread: boolean) => {
    for (const s of changed) {
      request(machineId, { command: "set_unread", session_id: s.id, unread }).catch(reportFailure);
    }
  };

  const toggleUnread = (target: TopicEntry) => {
    if (!isOnline(target.device)) return;
    const { unread, sessions: changed } = unreadToggle(target.topic);
    if (unread) setKeptUnread(changed.map((s) => s.id));
    setUnread(target.machineId, changed, unread);
  };

  const unreadTopics = topics.filter(
    (t) => isOnline(t.device) && t.topic.sessions.some((s) => s.unread),
  );
  const markAllRead = () => {
    for (const t of unreadTopics) {
      setUnread(t.machineId, t.topic.sessions.filter((s) => s.unread), false);
    }
  };

  /** Its page has its topics and the MCP servers its agents get. */
  const openWorkspace = (target = entry) => {
    if (target) open({ kind: "workspace", machineId: target.machineId, workspaceId: target.workspace.id });
  };

  const renameTopic = (target: TopicEntry) => {
    if (!isOnline(target.device)) return;
    setSheet({ kind: "rename", machineId: target.machineId, topic: target.topic });
  };

  /** Archives straight away when that loses nothing, and asks first when it would. */
  const archiveTopic = (target: TopicEntry) => {
    if (!isOnline(target.device)) return;
    const leaving: Leaving = {
      machineId: target.machineId,
      workspace: target.workspace,
      topic: target.topic,
      fromSidebar: inSidebar(),
    };
    setError(null);
    request(target.machineId, { command: "archive_topic", topic_id: target.topic.id })
      .then((output) => {
        if (output.output === "archive_risk") {
          setSheet({ kind: "archive", ...leaving, risk: output.risk });
        } else {
          afterArchiving(leaving);
        }
      })
      .catch(reportFailure);
  };

  /** The keyboard stays on its side. Archiving the shown topic moves on to one next to it. */
  const afterArchiving = (leaving: Leaving) => {
    const { machineId, workspace, topic, fromSidebar } = leaving;
    const stayOnSide = fromSidebar ? () => requestAnimationFrame(focusSidebar) : focusPane;
    if (!isShown({ kind: "topic", machineId, topicId: topic.id })) {
      stayOnSide();
      return;
    }
    const next = landingAfterArchiving(machineId, workspace, topic.id);
    preview(next);
    focusWhenShown.current = next.kind === "new_topic" ? focusPane : stayOnSide;
  };

  /** Whether what's shown is in the workspace: its page, a topic in it, or a new topic there. */
  const showsWorkspace = (machineId: string, workspace: Workspace) =>
    view !== null &&
    "machineId" in view &&
    view.machineId === machineId &&
    ((view.kind === "workspace" && view.workspaceId === workspace.id) ||
      (view.kind === "new_topic" && view.workspaceId === workspace.id) ||
      (view.kind === "topic" && workspace.topics.some((t) => t.id === view.topicId)));

  /** Closes straight away when no agent would stop, and asks first when one would. The shown
   * workspace gives way to its device's page, where it's now among the closed ones. */
  const closeWorkspace = (machineId: string, workspace: Workspace) => {
    const device = devices.find((d) => d.state?.machine.id === machineId);
    if (!device || !isOnline(device)) return;
    const fromSidebar = inSidebar();
    const leaving = showsWorkspace(machineId, workspace);
    const afterClosing = () => {
      const stayOnSide = fromSidebar ? () => requestAnimationFrame(focusSidebar) : focusPane;
      if (!leaving) {
        stayOnSide();
        return;
      }
      preview({ kind: "device", machineId });
      focusWhenShown.current = stayOnSide;
    };
    const running = runningIn(workspace);
    if (running > 0) {
      const agents = running === 1 ? "An agent is" : `${running} agents are`;
      setSheet({
        kind: "confirm",
        machineId,
        where: `Close ${workspace.name}`,
        hint: `${agents} working in it. Closing stops ${running === 1 ? "it" : "them"}.`,
        action: "Stop and close",
        command: { command: "close_workspace", workspace_id: workspace.id, force: true },
        then: afterClosing,
      });
      return;
    }
    setError(null);
    request(machineId, { command: "close_workspace", workspace_id: workspace.id })
      .then(afterClosing)
      .catch(reportFailure);
  };

  /** What a workspace offers, with what runs it. Nothing while its device can't be reached. */
  const workspaceActions = (machineId: string, workspaceId: string): Runnable[][] => {
    const device = devices.find((d) => d.state?.machine.id === machineId);
    const workspace = device?.state?.workspaces.find((w) => w.id === workspaceId);
    if (!device || !workspace || !isOnline(device)) return [];
    const workspaces = device.state?.workspaces ?? [];
    const index = workspaces.indexOf(workspace);
    const place = (to: number) => () => moveWorkspaceTo(machineId, workspace.id, to);
    return withRuns(workspaceItems({ up: index > 0, down: index < workspaces.length - 1 }), {
      "new-topic": () => createTopicIn(device, workspace),
      "move-up": place(index - 1),
      "move-down": place(index + 1),
      "close-workspace": () => closeWorkspace(machineId, workspace),
    });
  };

  /** What a device's sidebar row offers. */
  const deviceMenu = (url: string): MenuGroups => {
    const index = devices.findIndex((device) => device.url === url);
    if (index < 0) return [];
    const place = (to: number) => () => order.moveDevice(url, to);
    return asMenu(
      withRuns(deviceItems({ up: index > 0, down: index < devices.length - 1 }), {
        "move-up": place(index - 1),
        "move-down": place(index + 1),
      }),
    );
  };

  const moveTopicTo = (machineId: string, workspaceId: string, topicId: string, index: number) =>
    void order.moveTopic(machineId, workspaceId, topicId, index).catch(reportFailure);

  const moveWorkspaceTo = (machineId: string, workspaceId: string, index: number) =>
    void order.moveWorkspace(machineId, workspaceId, index).catch(reportFailure);

  const moveToFolder = (target: TopicEntry, choice: MoveChoice) => {
    if (!isOnline(target.device)) return;
    if (target.topic.sessions.some(isActive)) {
      setSheet({ kind: "move", machineId: target.machineId, topic: target.topic, choice });
      return;
    }
    setError(null);
    request(target.machineId, {
      command: "move_topic",
      topic_id: target.topic.id,
      to: choice.target,
    }).catch(reportFailure);
  };

  const nextRequest = () => {
    const index = requests.findIndex(
      (item) => item.sessionId === session?.id && item.entry === entry,
    );
    const next = requests[(index + 1) % requests.length];
    if (next) openRequest(next);
  };

  const toggleSidebar = () => (inSidebar() ? focusPane() : focusSidebar());

  /** What a topic offers, with what runs it. Nothing while its device can't be reached. */
  const topicActions = (target: TopicEntry): Runnable[][] => {
    if (!isOnline(target.device)) return [];
    const toggle = unreadToggle(target.topic);
    const { topics: siblings } = target.workspace;
    const index = siblings.indexOf(target.topic);
    const place = (to: number) => () =>
      moveTopicTo(target.machineId, target.workspace.id, target.topic.id, to);
    const groups = withRuns(
      topicItems({
        toggle: { unread: toggle.unread, count: toggle.sessions.length },
        place: { up: index > 0, down: index < siblings.length - 1 },
      }),
      {
        "rename-topic": () => renameTopic(target),
        "toggle-unread": () => toggleUnread(target),
        "move-topic": () => {},
        "move-up": place(index - 1),
        "move-down": place(index + 1),
        "open-workspace": () => openWorkspace(target),
        "import-conversation": () => openImport(target),
        "archive-topic": () => archiveTopic(target),
      },
    );
    // There are only ever a few places to move to, so they're chosen right in the menu.
    const places = moveChoices(target.topic, target.workspace.path).map((choice) => ({
      id: `move/${choice.id}`,
      label: choice.label,
      run: () => moveToFolder(target, choice),
    }));
    return groups.map((group) =>
      group.map((item) => (item.id === "move-topic" ? { ...item, items: places } : item)),
    );
  };

  /** What's about every topic at once, with what runs it. */
  const appActions = (): Runnable[][] =>
    withRuns(
      // This machine's page offers joining while its daemon is up, so the menu only does when
      // there's no such page.
      appItems({ requests: requests.length, unread: unreadTopics.length, canJoinNet: !localDevice && !!joinNet }),
      {
        next: nextRequest,
        "mark-all-read": markAllRead,
        "join-net": () => joinNet?.(),
      },
    );

  const asMenu = (groups: Runnable[][]): MenuGroups =>
    groups.map((group) =>
      group.map(({ id, label, key, items, run }) => ({ id, label, keys: key && keysLabel(key), items, run })),
    );

  /** The tab bar's menu: what the topic offers, then what the shown tab offers: copying with the
   * keyboard, and how an agent's tab shows its work, which is a setting and so works while the
   * device is away. */
  const tabBarMenu = (target: TopicEntry): MenuGroups => {
    const groups = asMenu(topicActions(target));
    const tab: MenuItem[] = [];
    if (session || shownTask || shownTerminal || shownDiff) {
      tab.push({
        id: "copy-mode",
        label: "Copy with the keyboard",
        keys: keysLabel("global.copy"),
        run: startCopyFromMenu,
      });
    }
    if (session) {
      tab.push({
        id: "toggle-steps",
        label: showsSteps() ? "Fold tool calls" : "Show tool calls",
        run: toggleSteps,
      });
    }
    return tab.length > 0 ? [...groups, tab] : groups;
  };

  /** A topic's menu, for a right click on its row. */
  const topicMenu = (machineId: string, topicId: string): MenuGroups => {
    const target = topics.find((t) => t.machineId === machineId && t.topic.id === topicId);
    return target ? asMenu(topicActions(target)) : [];
  };

  /** A workspace's menu, for its sidebar row, its row on the device's page and a right click. */
  const workspaceMenu = (machineId: string, workspaceId: string): MenuGroups =>
    asMenu(workspaceActions(machineId, workspaceId));

  /** Every global action and what runs it, for their keys and for the config's tectr.act. */
  const globalCommands = (): [ActionId, () => void][] => {
    const moveInWorkspaces = (step: number) => () => {
      if (entry) moveWorkspace(step);
      else moveTopic(step);
    };
    const commands: [ActionId, () => void][] = [
      ["global.prev_topic", () => moveTopic(-1)],
      ["global.next_topic", () => moveTopic(1)],
      ["global.prev_workspace", moveInWorkspaces(-1)],
      ["global.next_workspace", moveInWorkspaces(1)],
      ["global.toggle_sidebar", toggleSidebar],
      ["global.new_tab", newTab],
      ["global.next_request", nextRequest],
      ["global.interrupt", interrupt],
      ["global.close_tab", () => closeTab()],
      ["global.copy", startShownCopy],
      ["global.prev_tab", () => moveTab(-1)],
      ["global.next_tab", () => moveTab(1)],
    ];
    TAB_ACTIONS.forEach((id, index) => {
      commands.push([
        id,
        () => {
          const target = tabIds[index];
          if (entry && target) selectTab(entry.topic.id, target);
        },
      ]);
    });
    return commands;
  };
  // What the config asks for arrives after a round trip, by when this render's state is old.
  const globalCommandsNow = useRef(globalCommands);
  globalCommandsNow.current = globalCommands;

  /** Runs the global actions the config asked for, once it answers. */
  const runConfig = (asked: Promise<string[]>) => {
    asked
      .then((ids) => {
        const commands = globalCommandsNow.current();
        for (const id of ids) commands.find(([known]) => known === id)?.[1]();
      })
      .catch(reportFailure);
  };

  // What the config's focus handlers and bound keys hear about: what's shown right now.
  const focusMachine = (entry?.device ?? pageDevice)?.state?.machine;
  const focusWorkspace = entry?.workspace ?? pageWorkspace;
  const shownTabEntry = tabs.find((tab) => tab.id === shownTabId);
  const focusContext = {
    view: view?.kind ?? null,
    device: focusMachine && { id: focusMachine.id, name: focusMachine.name },
    workspace: focusWorkspace && {
      id: focusWorkspace.id,
      name: focusWorkspace.name,
      path: focusWorkspace.path,
    },
    topic: entry && {
      id: entry.topic.id,
      name: entry.topic.name,
      branch: topicWorktree(entry.topic)?.branch,
    },
    tab:
      entry && shownTabId
        ? {
            id: shownTabId,
            kind: onNewTab ? "new" : shownTabEntry?.kind === "session" ? "agent" : (shownTabEntry?.kind ?? "new"),
            title: shownTabEntry ? tabLabel(shownTabEntry) : "New tab",
            status: session && sessionState(session, isOnline(entry.device)),
          }
        : undefined,
  };
  const focusContextNow = useRef(focusContext);
  focusContextNow.current = focusContext;
  const focusKey = JSON.stringify(focusContext);

  // The config hears what's shown, the window's focus and the scheme once at the start and
  // whenever they change, and all of them again after it's read again, since that clears what
  // its handlers had put on top.
  // The settings arrive after the first render, and with them what the config listens to.
  const [configRuns, setConfigRuns] = useState(0);
  useEffect(() => onConfigReload(() => setConfigRuns((runs) => runs + 1)), []);
  const listening = settings?.events.join(" ") ?? "";
  useEffect(() => {
    runConfig(sendEvent("focus", focusContextNow.current));
  }, [focusKey, configRuns, listening]);
  useEffect(() => {
    runConfig(sendEvent("window", { focused }));
  }, [focused, configRuns, listening]);
  useEffect(() => {
    runConfig(sendEvent("scheme", { scheme: shownScheme() }));
    return onSchemeChange((scheme) => runConfig(sendEvent("scheme", { scheme })));
  }, [configRuns, listening]);

  // Every agent's status as last seen, so the config hears each change once.
  const seenStatus = useRef<Map<string, string> | null>(null);
  useEffect(() => {
    const before = seenStatus.current;
    const now = new Map<string, string>();
    for (const t of topics) {
      const online = isOnline(t.device);
      for (const s of t.topic.sessions) {
        const status = sessionState(s, online);
        now.set(s.id, status);
        const previous = before?.get(s.id);
        // The first look is where things stand, which isn't news.
        if (!before || previous === undefined || previous === status || !handles("session")) continue;
        const state = t.device.state;
        if (!state) continue;
        runConfig(
          sendEvent("session", {
            device: { id: state.machine.id, name: state.machine.name },
            workspace: { id: t.workspace.id, name: t.workspace.name, path: t.workspace.path },
            topic: { id: t.topic.id, name: t.topic.name, branch: topicWorktree(t.topic)?.branch },
            session: { id: s.id, title: sessionLabel(s), status },
            previous,
          }),
        );
      }
    }
    seenStatus.current = now;
  }, [devices]);

  /** Opens the config in the editor the config names, or the system's. */
  const showConfig = () => void openConfig().catch(reportFailure);

  // Registered on every render, so the handlers always see the current state.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      // A sheet or a dropdown owns the keyboard, and so does a screen's own sheet.
      if (sheet || overlayOpen()) return;

      // The config's own keys come first: binding a key the app has is asking for it.
      for (let index = 0; index < bindCount(); index++) {
        if (act(event, `bind.${index}`, () => runConfig(runBind(index, focusContextNow.current)))) return;
      }
      if (globalCommands().some(([id, run]) => act(event, id, run))) return;

      const active = document.activeElement;
      const row = pointedRow() ?? (inSidebar() ? (active as HTMLElement) : null);
      if (row && act(event, "sidebar.add", () => pressAdd(row))) return;
      const rowTopic =
        row &&
        topics.find((t) => t.machineId === row.dataset.machine && t.topic.id === row.dataset.topic);
      if (rowTopic && act(event, "sidebar.rename", () => renameTopic(rowTopic))) return;
      if (rowTopic && act(event, "sidebar.archive", () => archiveTopic(rowTopic))) return;
      // A workspace's sidebar row, or else its row on the device's page that has the keyboard.
      const workspaceRow = row
        ? row.dataset.topic
          ? null
          : row
        : active instanceof HTMLElement
          ? active.closest<HTMLElement>(".device-workspace")
          : null;
      const machine = workspaceRow?.dataset.machine;
      const rowWorkspace = devices
        .find((d) => machine !== undefined && d.state?.machine.id === machine)
        ?.state?.workspaces.find((w) => w.id === workspaceRow?.dataset.workspace);
      if (
        machine &&
        rowWorkspace &&
        act(event, "sidebar.archive", () => closeWorkspace(machine, rowWorkspace))
      ) {
        return;
      }
      if (rowTopic && act(event, "sidebar.toggle_unread", () => toggleUnread(rowTopic))) return;
      if (inPane(event)) {
        // A question backs out to the transcript first, on its own key.
        const inQuestion = event.target instanceof Element && event.target.closest(".question");
        if (!inQuestion) act(event, "pane.back", focusSidebar);
      }
    };
    // Capturing sees the key before a sheet closes on it, so closing can't also leave the pane.
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  });

  return (
    // There is no title bar, so the window moves by its empty space: the gaps around the
    // panel, the sidebar's top and the tab bar.
    <div className="app" data-tauri-drag-region>
      <Sidebar
        devices={devices}
        view={view}
        onView={open}
        onPreview={preview}
        appMenu={asMenu(appActions())}
        topicMenu={topicMenu}
        workspaceMenu={workspaceMenu}
        deviceMenu={deviceMenu}
        onAddWorkspace={addWorkspaceOn}
        onNewTopic={createTopicIn}
        onMoveDevice={order.moveDevice}
        onMoveWorkspace={moveWorkspaceTo}
        onMoveTopic={moveTopicTo}
      />
      {/* The new topic screen has nothing of a topic's to frame yet, so the panel steps aside and
          the screen sits on the window's background beside the sidebar. */}
      <main className={view?.kind === "new_topic" ? "main bare" : "main"}>
        <ConfigProblems problems={settings?.problems ?? []} onOpen={showConfig} />
        {view?.kind === "new_topic" ? (
          <NewTopic
            devices={devices}
            machineId={view.machineId}
            workspaceId={view.workspaceId}
            atRoot={newTopicAtRoot}
            onAtRoot={setNewTopicAtRoot}
            onWorkspace={(machineId, workspaceId) =>
              preview({ kind: "new_topic", machineId, workspaceId })
            }
            onSettings={openDevicePage}
            onCancel={() => {
              const back = navigation.beforeNewTopic;
              const gone =
                back?.kind === "device"
                  ? !devices.some((d) => d.state?.machine.id === back.machineId)
                  : back?.kind === "workspace"
                  ? !devices.some(
                      (d) =>
                        d.state?.machine.id === back.machineId &&
                        d.state.workspaces.some((w) => w.id === back.workspaceId),
                    )
                  : back?.kind !== "topic" ||
                    !topics.some(
                      (t) => t.machineId === back.machineId && t.topic.id === back.topicId,
                    );
              // With no topic to go back to, the screen stays and keeps its draft.
              if (gone) {
                focusSidebar();
                return;
              }
              setNewTopicAtRoot(true);
              open(back);
            }}
            onStarted={onTopicStarted}
            onImport={onTopicImport}
            onStalled={onTopicStalled}
          />
        ) : view?.kind === "workspace" && pageDevice && pageWorkspace ? (
          <>
            <DeviceNoticeLine device={pageDevice} onReconnect={reconnectNow} />
            {error && <p className="error main-error">{error}</p>}
            <WorkspacePage
              key={`${view.machineId}/${view.workspaceId}`}
              device={pageDevice}
              workspace={pageWorkspace}
              menuEnd={asMenu(
                workspaceActions(view.machineId, view.workspaceId).map((group) =>
                  group.filter((item) => item.id === "close-workspace"),
                ),
              ).filter((group) => group.length > 0)}
              onOpenTopic={(topicId) => open({ kind: "topic", machineId: view.machineId, topicId })}
              onNewTopic={() => createTopicIn(pageDevice, pageWorkspace)}
            />
          </>
        ) : view?.kind === "clone" && pageDevice ? (
          <>
            <DeviceNoticeLine device={pageDevice} onReconnect={reconnectNow} />
            {error && <p className="error main-error">{error}</p>}
            <ClonePage
              key={`${view.machineId}/${view.url}`}
              device={pageDevice}
              url={view.url}
              onCloned={(workspaceId) =>
                open({ kind: "workspace", machineId: view.machineId, workspaceId })
              }
              onGone={() => open({ kind: "device", machineId: view.machineId })}
            />
          </>
        ) : view?.kind === "device" && pageDevice ? (
          <>
            <DeviceNoticeLine device={pageDevice} onReconnect={reconnectNow} />
            {error && <p className="error main-error">{error}</p>}
            <DevicePage
              key={view.machineId}
              device={pageDevice}
              workspaceMenu={(workspaceId) => workspaceMenu(view.machineId, workspaceId)}
              onOpenWorkspace={(workspaceId) =>
                open({ kind: "workspace", machineId: view.machineId, workspaceId })
              }
              onAddWorkspace={() => addWorkspaceOn(pageDevice)}
              onConfirm={setSheet}
              net={{
                devices,
                nets,
                onCreateNet: createNet,
                onJoinNet: joinNet,
                onAddDevice: (net) => {
                  const daemon = onlineIn(net);
                  return daemon && (() => void addDeviceTo(daemon).catch(reportFailure));
                },
                onRemove: removeFromNet,
                onOpenDevice: (device) => device.state && openDevicePage(device.state.machine.id),
              }}
            />
          </>
        ) : entry ? (
          <>
            <div className="tab-bar" data-tauri-drag-region>
              <div className="tabs" role="tablist" data-tauri-drag-region>
                {tabIds.map((id, index) => {
                  const s = sessions.find((other) => other.id === id);
                  const tab = tabs.find((other) => other.id === id);
                  const label = tab ? tabLabel(tab) : "New tab";
                  const shown = id === shownTabId;
                  return (
                    <div key={id} className={`tab ${shown ? "shown" : ""}`}>
                      <button
                        role="tab"
                        aria-selected={shown}
                        className="tab-open"
                        title={index < 9 ? keysLabel(TAB_ACTIONS[index]) : undefined}
                        onClick={() => selectTab(entry.topic.id, id)}
                      >
                        {s && <StatusIcon state={sessionState(s, isOnline(entry.device))} />}
                        {tab?.kind === "terminal" && <Icon name="terminal" />}
                        {tab?.kind === "diff" && <Icon name="diff" />}
                        {tab?.kind === "task" && (
                          <StatusIcon state={taskState(tab.task.status, isOnline(entry.device))} />
                        )}
                        <span className="tab-label">{label}</span>
                      </button>
                      {canCloseTab(id) && (
                        <button
                          className="tab-close"
                          tabIndex={-1}
                          // Its key closes the tab that's showing, so only that one names it.
                          title={shown ? titled("Close", "global.close_tab") : "Close"}
                          aria-label={`Close ${label}`}
                          // It goes away with its tab, which would leave focus nowhere.
                          onMouseDown={(event) => event.preventDefault()}
                          onClick={() => closeTab(id)}
                        >
                          <Icon name="remove" />
                        </button>
                      )}
                    </div>
                  );
                })}
                <button
                  className="add"
                  disabled={!isOnline(entry.device)}
                  title={titled("New tab", "global.new_tab")}
                  aria-label="New tab"
                  onClick={newTab}
                >
                  <Icon name="add" />
                </button>
              </div>
              <MenuButton
                label="Topic actions"
                className="icon-button"
                groups={tabBarMenu(entry)}
                title={
                  isOnline(entry.device)
                    ? `Actions for ${entry.topic.name}`
                    : `${entry.device.state?.machine.name ?? entry.device.url} is offline`
                }
              >
                <Icon name="more" />
              </MenuButton>
            </div>
            <DeviceNoticeLine device={entry.device} onReconnect={reconnectNow} />
            {error && <p className="error main-error">{error}</p>}
            {session ? (
              <AgentPane
                key={session.id}
                machineId={entry.machineId}
                session={session}
                provider={entry.device.state?.providers?.find((p) => p.agent === session.agent)}
                online={isOnline(entry.device)}
                approvals={approvals}
                questions={questions}
                options={entry.device.state?.session_options?.[session.id] ?? NO_OPTIONS}
                draft={entry.device.state?.drafts?.[session.id] ?? ""}
                draftImages={entry.device.state?.draft_images?.[session.id] ?? NO_IMAGES}
                commands={entry.device.state?.commands?.[session.id]}
                worktree={topicWorktree(entry.topic)}
                folder={topicWorktree(entry.topic)?.path ?? entry.workspace.path}
                onInterrupt={isActive(session) ? interrupt : undefined}
                onBranched={(id) => selectStartedTab(entry.topic.id, id)}
                isNew={session.id === newAgent}
              />
            ) : shownTerminal ? (
              <Suspense fallback={<div className="pane terminal" />}>
                <TerminalPane
                  key={shownTerminal.id}
                  machineId={entry.machineId}
                  terminal={shownTerminal}
                  online={isOnline(entry.device)}
                />
              </Suspense>
            ) : shownTask?.kind === "task" ? (
              <TaskPane
                key={shownTask.id}
                machineId={entry.machineId}
                sessionId={shownTask.sessionId}
                task={shownTask.task}
                from={taskOwner ? sessionLabel(taskOwner) : "its agent"}
                online={isOnline(entry.device)}
              />
            ) : shownDiff ? (
              <DiffPane
                key={shownDiff.id}
                machineId={entry.machineId}
                topic={entry.topic}
                diff={shownDiff}
                online={isOnline(entry.device)}
                onConfirm={setSheet}
              />
            ) : (
              <NewTab
                key={entry.topic.id}
                entry={entry}
                online={isOnline(entry.device)}
                state={newTabStates[entry.topic.id] ?? NEW_TAB_STATE}
                onState={(state) => setNewTabState(entry.topic.id, state)}
                onChoose={chooseInNewTab}
                onImport={importConversation}
              />
            )}
          </>
        ) : (
          <Welcome
            devices={devices}
            topics={topics}
            onAddWorkspace={firstOnline && (() => addWorkspaceOn(firstOnline))}
          />
        )}
      </main>
      {sheet && (
        <Sheets
          sheet={sheet}
          workspaces={
            ("machineId" in sheet
              ? devices.find((d) => d.state?.machine.id === sheet.machineId)?.state?.workspaces
              : undefined) ?? []
          }
          joinRequests={
            ("machineId" in sheet
              ? devices.find((d) => d.state?.machine.id === sheet.machineId)?.state?.join_requests
              : undefined) ?? []
          }
          onClose={() => setSheet(null)}
          // The clone's page shows it going, and once it's a workspace, the workspace's page takes
          // its place, unless someone has gone elsewhere meanwhile. The clone's page also does this
          // by itself, for a client that wasn't the one to start it.
          onCloning={(machineId, url) => open({ kind: "clone", machineId, url })}
          onCloned={(machineId, workspace) => {
            const now = viewNow.current;
            if (now?.kind === "clone" && now.machineId === machineId) {
              open({ kind: "workspace", machineId, workspaceId: workspace.id });
            }
          }}
          // A clone refused before it started never shows in the device's state, so its page would
          // wait for nothing.
          onCloneFailed={(machineId, url, message) => {
            const now = viewNow.current;
            const kept = devicesNow.current
              .find((d) => d.state?.machine.id === machineId)
              ?.state?.clones?.some((c) => c.url === url);
            if (now?.kind === "clone" && now.url === url && !kept) setError(message);
          }}
          onDone={(output) => {
            // Its page is where its MCP servers are chosen, and what it already has shows.
            if (output.output === "workspace" && sheet.kind === "workspace") {
              open({ kind: "workspace", machineId: sheet.machineId, workspaceId: output.workspace.id });
            }
            if (sheet.kind === "confirm") sheet.then?.(output);
            // The tab can already be gone by now, so this can't wait for the change.
            if (sheet.kind === "close") focusPane();
            if (sheet.kind === "archive") afterArchiving(sheet);
          }}
        />
      )}
      <Toasts />
    </div>
  );
}

/** Says so while the shown topic's device is away, slow to answer or not answering, so a key
 * that seems to do nothing has its reason on screen. */
function DeviceNoticeLine({ device, onReconnect }: { device: Device; onReconnect: () => void }) {
  const waiting = useWaiting(device.state?.machine.id);
  const notice = deviceNotice(device, waiting);
  if (!notice) return null;
  return (
    <p className="main-notice" role="status" title={notice.detail}>
      <span>{notice.text}</span>
      {notice.reconnect && (
        // Focus stays in the pane, where the keys are.
        <button
          className="button"
          onMouseDown={(event) => event.preventDefault()}
          onClick={onReconnect}
        >
          Reconnect
        </button>
      )}
    </p>
  );
}

function Empty({ children }: { children: React.ReactNode }) {
  return <div className="pane empty">{children}</div>;
}

/** The window with nothing open says what to do next, with the button that does it. */
function Welcome({
  devices,
  topics,
  onAddWorkspace,
}: {
  devices: Device[];
  topics: TopicEntry[];
  onAddWorkspace?: () => void;
}) {
  if (!devices.some(isOnline)) {
    const failure = devices
      .map(connectionProblem)
      .find(Boolean);
    return (
      <Empty>
        <p>No device is reachable. Start a daemon on this machine:</p>
        <pre className="code empty-code">cargo run -p daemon</pre>
        {failure && <p className="empty-keys">{failure}</p>}
      </Empty>
    );
  }
  if (topics.length === 0) {
    return (
      <Empty>
        <p>Add a workspace, then create a topic in it</p>
        {onAddWorkspace && (
          <button className="button primary" onClick={onAddWorkspace}>
            Add a workspace
          </button>
        )}
      </Empty>
    );
  }
  return (
    <Empty>
      <p>Choose a topic in the sidebar</p>
    </Empty>
  );
}
