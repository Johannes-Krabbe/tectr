import { useEffect, useRef } from "react";
import { type Provider, request } from "./engine";
import { ImportConversation } from "./ImportConversation";
import { act, type ActionId } from "./keybinds";
import { focusPane, inPane } from "./keys";
import { startingSettings } from "./model";
import type { TopicEntry } from "./model";
import { Icon, type IconName } from "./ui/Icon";
import { Keys } from "./ui/StatusIcon";

/** What can be opened from a new tab. An agent comes with its provider, or none when the device
 * has none yet, which is a trip to its settings instead. */
export type TabChoice =
  | { kind: "agent"; provider: Provider | undefined }
  | { kind: "terminal" }
  | { kind: "diff" }
  | { kind: "import" };

/** What this client has done in a topic's new tab: whether it's on the import page. */
export interface NewTabState {
  importing: boolean;
}

export const NEW_TAB_STATE: NewTabState = { importing: false };

interface Row {
  id: string;
  label: string;
  icon: IconName;
  /** The letter that opens it, for the kinds opened often enough to have one. */
  action?: ActionId;
  meta?: string;
  choice: TabChoice;
}

/** One row per agent the device has, so choosing one starts it with nothing more to pick. Its
 * model, effort and mode are the provider's defaults until the message box's settings change
 * them. Only the first agent has the letter. Importing is rare, so it has none: arrows and
 * Enter, or a click, reach it. */
function rowsFor(providers: Provider[]): Row[] {
  const agents: Row[] =
    providers.length === 0
      ? [
          {
            id: "agent",
            label: "Agent",
            icon: "agent",
            action: "new_tab.agent",
            meta: "Add a provider",
            choice: { kind: "agent", provider: undefined },
          },
        ]
      : providers.map((provider, index) => ({
          id: `agent/${provider.agent}`,
          // Which agent only needs saying when there's a choice of them.
          label: providers.length > 1 ? provider.name : "Agent",
          icon: "agent",
          action: index === 0 ? "new_tab.agent" : undefined,
          choice: { kind: "agent", provider },
        }));
  return [
    ...agents,
    {
      id: "terminal",
      label: "Terminal",
      icon: "terminal",
      action: "new_tab.terminal",
      choice: { kind: "terminal" },
    },
    { id: "diff", label: "Diff", icon: "diff", action: "new_tab.diff", choice: { kind: "diff" } },
    { id: "import", label: "Import a conversation", icon: "import", choice: { kind: "import" } },
  ];
}

/** Starts an agent in the topic with the provider's defaults and answers with its tab's ID. It
 * gets no prompt, so its slash commands are listed by the time the first message is typed. */
export async function startAgent(machineId: string, topicId: string, provider: Provider) {
  const settings = startingSettings(provider);
  if (!settings) throw new Error(`${provider.name} offers no permission mode`);
  const started = await request(machineId, {
    command: "start_session",
    topic_id: topicId,
    agent: provider.agent,
    ...settings,
  });
  if (started.output !== "session") throw new Error("The daemon didn't start an agent");
  return started.session.id;
}

/** Where a topic's next tab starts: choose what it is. Nothing here needs setting up, so
 * choosing opens it, except importing, which is a page of its own. */
export function NewTab({
  entry,
  online,
  state,
  onState,
  onChoose,
  onImport,
}: {
  entry: TopicEntry;
  /** Nothing can be opened on a device that's away. */
  online: boolean;
  state: NewTabState;
  onState: (state: NewTabState) => void;
  /** Opens the agent, terminal or diff in the new tab's place. */
  onChoose: (choice: TabChoice) => void;
  /** Carries on a Claude Code or Codex conversation here, chosen in the tab. */
  onImport: (agent: string, id: string) => void;
}) {
  if (state.importing) {
    return (
      <ImportConversation
        entry={entry}
        onImport={onImport}
        onBack={() => {
          onState({ importing: false });
          focusPane();
        }}
      />
    );
  }
  return (
    <div className="pane create">
      <TabKinds
        providers={entry.device.state?.providers ?? []}
        disabled={!online}
        onChoose={(choice) => {
          if (choice.kind === "import") {
            onState({ importing: true });
            focusPane();
          } else {
            onChoose(choice);
          }
        }}
      />
    </div>
  );
}

/** The list of what a tab can be, shared by a new tab and the new topic screen. It's a list
 * rather than a form, so whatever is chosen opens straight away. */
export function TabKinds({
  providers,
  disabled,
  autoFocus = false,
  onChoose,
  onCancel,
}: {
  providers: Provider[];
  disabled: boolean;
  autoFocus?: boolean;
  onChoose: (choice: TabChoice) => void;
  /** What `new_topic.cancel` does, on the screen that has one. */
  onCancel?: () => void;
}) {
  const list = useRef<HTMLDivElement>(null);
  const rows = rowsFor(providers);
  // Read through a ref, because the listener is added once.
  const latest = useRef({ rows, disabled, onChoose, onCancel });
  latest.current = { rows, disabled, onChoose, onCancel };

  useEffect(() => {
    // Shown by the sidebar's keys landing on a Create a topic row, the keyboard stays there.
    if (!autoFocus || document.activeElement?.closest(".side")) return;
    list.current?.querySelector<HTMLElement>("button:not(:disabled)")?.focus();
  }, []);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!inPane(event)) return;
      const { rows, disabled, onChoose, onCancel } = latest.current;
      if (onCancel && act(event, "new_topic.cancel", onCancel)) return;
      const choices = [...(list.current?.querySelectorAll("button:not(:disabled)") ?? [])];
      const focused = choices.findIndex((button) => button === document.activeElement);
      const move = (step: number) => {
        const from = focused === -1 && step < 0 ? 0 : focused;
        const next = choices[(from + step + choices.length) % choices.length];
        if (next instanceof HTMLElement) next.focus();
      };
      const handled = rows.some(
        ({ action, choice }) =>
          action !== undefined && act(event, action, () => !disabled && onChoose(choice)),
      );
      if (handled) return;
      // A control beside the list, like the new topic screen's pickers, keeps its own Enter
      // and arrows.
      const { activeElement } = document;
      const beside =
        activeElement instanceof HTMLElement &&
        activeElement !== document.body &&
        !list.current?.contains(activeElement);
      if (beside) return;
      if (act(event, "new_tab.up", () => move(-1))) return;
      if (act(event, "new_tab.down", () => move(1))) return;
      act(event, "new_tab.confirm", () => {
        const chosen = choices[focused === -1 ? 0 : focused];
        if (chosen instanceof HTMLElement) chosen.click();
      });
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  return (
    <div ref={list} className="new-tab" role="menu" aria-label="New tab">
      {rows.map((row) => (
        <button
          key={row.id}
          type="button"
          role="menuitem"
          className="new-tab-kind"
          disabled={disabled}
          onClick={() => onChoose(row.choice)}
        >
          <Icon name={row.icon} />
          <span className="name">{row.label}</span>
          {row.meta && <span className="meta">{row.meta}</span>}
          {row.action && <Keys action={row.action} />}
        </button>
      ))}
    </div>
  );
}
