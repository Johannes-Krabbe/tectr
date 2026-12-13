import { Select } from "@base-ui/react/select";
import { useRef, useState } from "react";
import { type Device, errorText, request, type Topic } from "./engine";
import { diffDefaultScope } from "./keybinds";
import { isOnline } from "./model";
import { startAgent, type TabChoice, TabKinds } from "./NewTab";
import { Icon } from "./ui/Icon";
import { Choice, Picker } from "./ui/Picker";

type Place = "worktree" | "root";

const PLACE_LABEL: Record<Place, string> = {
  worktree: "New worktree",
  root: "Repo root",
};

const PLACES: Place[] = ["root", "worktree"];

const placeOf = (machineId: string, workspaceId: string) => `${machineId}/${workspaceId}`;

/** Starts a topic anywhere: pick a workspace and where to work, then what its first tab is,
 * from the same list as a new tab. Choosing makes the topic, so an agent starts with nothing
 * typed and its slash commands are there for the first message. The workspace comes from the
 * view, so whatever opened this screen can preset it. */
export function NewTopic({
  devices,
  machineId,
  workspaceId,
  atRoot,
  onAtRoot,
  onWorkspace,
  onSettings,
  onCancel,
  onStarted,
  onImport,
  onStalled,
}: {
  devices: Device[];
  machineId: string;
  workspaceId: string;
  atRoot: boolean;
  onAtRoot: (atRoot: boolean) => void;
  onWorkspace: (machineId: string, workspaceId: string) => void;
  onSettings: (machineId: string) => void;
  onCancel: () => void;
  onStarted: (machineId: string, topicId: string, tabId: string) => void;
  /** The topic exists, and its new tab goes on to choosing a conversation. */
  onImport: (machineId: string, topicId: string) => void;
  /** The topic exists but its first tab didn't open, so retrying here would make a second one. */
  onStalled: (machineId: string, topicId: string, reason: string) => void;
}) {
  const [picking, setPicking] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // A ref rather than state, so a second press before the first renders can't make two topics.
  const busy = useRef(false);
  const place: Place = atRoot ? "root" : "worktree";

  const device = devices.find((d) => d.state?.machine.id === machineId);
  const workspace = device?.state?.workspaces.find((w) => w.id === workspaceId);
  const online = device !== undefined && isOnline(device);
  const choices = devices.flatMap((d) =>
    (d.state?.workspaces ?? []).map((w) => ({
      value: placeOf(d.state!.machine.id, w.id),
      machineId: d.state!.machine.id,
      workspaceId: w.id,
    })),
  );

  const control = (name: string) => ({
    open: picking === name,
    onOpenChange: (open: boolean) => setPicking(open ? name : null),
  });

  /** Opens the chosen kind in the new topic and answers with its tab, or null for importing,
   * which stays the topic's new tab. */
  const openIn = async (topicId: string, choice: TabChoice): Promise<string | null> => {
    switch (choice.kind) {
      case "agent":
        if (!choice.provider) throw new Error("This device has no agent to start");
        return startAgent(machineId, topicId, choice.provider);
      case "terminal": {
        const output = await request(machineId, {
          command: "open_terminal",
          topic_id: topicId,
          cols: 80,
          rows: 24,
        });
        if (output.output !== "terminal") throw new Error("The daemon didn't open a terminal");
        return output.terminal.id;
      }
      case "diff": {
        const output = await request(machineId, {
          command: "open_diff",
          topic_id: topicId,
          scope: { kind: diffDefaultScope() },
        });
        if (output.output !== "diff") throw new Error("The daemon didn't open a diff");
        return output.diff.id;
      }
      case "import":
        return null;
    }
  };

  const choose = async (choice: TabChoice) => {
    if (busy.current || !online || !workspace) return;
    // Without an agent to start, there's nothing to make a topic for yet.
    if (choice.kind === "agent" && !choice.provider) {
      onSettings(machineId);
      return;
    }
    busy.current = true;
    setError(null);
    try {
      const created = await request(machineId, {
        command: "create_topic",
        workspace_id: workspaceId,
        name: null,
        at_root: atRoot,
      });
      if (created.output !== "topic") throw new Error("The daemon didn't create a topic");
      const topic: Topic = created.topic;
      try {
        const tabId = await openIn(topic.id, choice);
        // The screen stays until the topic arrives, and stays busy so it can't make another.
        if (tabId === null) onImport(machineId, topic.id);
        else onStarted(machineId, topic.id, tabId);
      } catch (reason) {
        onStalled(machineId, topic.id, errorText(reason));
      }
    } catch (reason) {
      busy.current = false;
      setError(errorText(reason));
    }
  };

  return (
    <div className="pane create new-topic-pane">
      <div className="new-topic">
        <div className="new-topic-head">
          <h1 className="new-topic-title">New topic</h1>
          <div className="create-selects">
            <Picker
              {...control("workspace")}
              label="Workspace"
              className="picker create-pick"
              value={placeOf(machineId, workspaceId)}
              onChange={(value) => {
                const chosen = choices.find((c) => c.value === value);
                if (chosen) onWorkspace(chosen.machineId, chosen.workspaceId);
              }}
              trigger={
                <>
                  <Icon name="workspace" />
                  <span className="create-pick-name">{workspace?.name ?? "Choose a workspace"}</span>
                  {device?.state && <span className="create-device">{device.state.machine.name}</span>}
                  <Icon name="fold" />
                </>
              }
            >
              {devices
                .filter((d) => d.state?.workspaces.length)
                .map((d) => (
                  <Select.Group key={d.url}>
                    <Select.GroupLabel className="select-device">{d.state!.machine.name}</Select.GroupLabel>
                    {d.state!.workspaces.map((w) => (
                      <Choice
                        key={w.id}
                        value={placeOf(d.state!.machine.id, w.id)}
                        label={w.name}
                        meta={isOnline(d) ? undefined : "Offline"}
                        disabled={!isOnline(d)}
                      />
                    ))}
                  </Select.Group>
                ))}
            </Picker>
            <Picker
              {...control("place")}
              label="Where to work"
              className="picker create-pick"
              value={place}
              onChange={(value) => onAtRoot(value === "root")}
              trigger={
                <>
                  <Icon name="branch" />
                  <span className="create-pick-name">{PLACE_LABEL[place]}</span>
                  <Icon name="fold" />
                </>
              }
            >
              {PLACES.map((option) => (
                <Choice key={option} value={option} label={PLACE_LABEL[option]} />
              ))}
            </Picker>
          </div>
        </div>
        <TabKinds
          providers={device?.state?.providers ?? []}
          disabled={!online || workspace === undefined}
          autoFocus
          onChoose={(choice) => void choose(choice)}
          onCancel={onCancel}
        />
        {device?.state && !online && <p className="error new-topic-error">{device.state.machine.name} is offline</p>}
        {error && <p className="error new-topic-error">{error}</p>}
      </div>
    </div>
  );
}
