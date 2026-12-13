import { type KeyboardEvent, useRef } from "react";
import type { Device, Workspace } from "./engine";
import type { View } from "./navigation";
import { act, titled } from "./keybinds";
import {
  cloneProgress,
  connectionProblem,
  deviceName,
  deviceStatus,
  isOnline,
  topicState,
} from "./model";
import { Icon } from "./ui/Icon";
import { type MenuGroups, RightClickMenu } from "./ui/Menu";
import { StatusIcon } from "./ui/StatusIcon";
import { useNow } from "./ui/useNow";
import { type Drop, useRowDrag } from "./useRowDrag";

interface Props {
  devices: Device[];
  view: View | null;
  onView: (view: View | null) => void;
  onPreview: (view: View | null) => void;
  /** What's about every topic at once, on a right click in the sidebar's empty space. */
  appMenu: MenuGroups;
  /** What a right click on a topic offers. */
  topicMenu: (machineId: string, topicId: string) => MenuGroups;
  /** What a right click on a workspace offers. */
  workspaceMenu: (machineId: string, workspaceId: string) => MenuGroups;
  /** What a right click on a device offers. */
  deviceMenu: (url: string) => MenuGroups;
  onAddWorkspace: (device: Device) => void;
  onNewTopic: (device: Device, workspace: Workspace) => void;
  /** Dragging puts a device, workspace or topic at `index` among its others, counted without
   * it. Workspaces stay on their device and topics in their workspace. */
  onMoveDevice: (url: string, index: number) => void;
  onMoveWorkspace: (machineId: string, workspaceId: string, index: number) => void;
  onMoveTopic: (machineId: string, workspaceId: string, topicId: string, index: number) => void;
}

/** The view a row shows as soon as the keyboard reaches it. */
function viewOf(row: HTMLElement): View | null {
  const { machine, topic, workspace, clone, newTopic } = row.dataset;
  if (!machine) return null;
  if (topic) return { kind: "topic", machineId: machine, topicId: topic };
  // An empty workspace's Create a topic row shows the screen it opens, so Enter only takes the
  // keyboard there.
  if (newTopic) return { kind: "new_topic", machineId: machine, workspaceId: newTopic };
  if (workspace) return { kind: "workspace", machineId: machine, workspaceId: workspace };
  if (clone) return { kind: "clone", machineId: machine, url: clone };
  return row.matches(".device") ? { kind: "device", machineId: machine } : null;
}

/** Walks every row marked `data-nav`, opening what it lands on while the sidebar keeps the
 * keyboard. Adding is handled in App. */
function onSidebarKey(event: KeyboardEvent<HTMLElement>, onPreview: (view: View | null) => void) {
  // A menu opened from here is drawn elsewhere on the page, but its keys still come up
  // through here, and they're the menu's.
  if (!(event.target instanceof Node) || !event.currentTarget.contains(event.target)) return;
  const row = event.target as HTMLElement;
  const rows = [...event.currentTarget.querySelectorAll<HTMLElement>("[data-nav]")];
  const index = rows.indexOf(row);
  const moveTo = (next: () => HTMLElement | null | undefined) => () => {
    const target = next();
    if (!target) return;
    target.focus();
    const shown = viewOf(target);
    if (shown) onPreview(shown);
  };
  const parent = () =>
    row.matches(".topic")
      ? row.parentElement?.querySelector<HTMLElement>(".row.workspace[data-nav]")
      : row.matches(".workspace, .clone")
        ? row.closest("section")?.querySelector<HTMLElement>(".row.device[data-nav]")
        : null;
  // Half of however many rows fit, like Ctrl+D and Ctrl+U move half a screen in Vim.
  const halfScreen = () => {
    const shown = (row.closest(".tree")?.clientHeight ?? 0) / (row.offsetHeight || 1);
    return Math.max(Math.floor(shown / 2), 1);
  };
  act(event, "sidebar.down", moveTo(() => rows[index + 1])) ||
    act(event, "sidebar.half_up", moveTo(() => rows[Math.max(index - halfScreen(), 0)])) ||
    act(
      event,
      "sidebar.half_down",
      moveTo(() => rows[Math.min(index + halfScreen(), rows.length - 1)]),
    ) ||
    act(event, "sidebar.center", () => row.scrollIntoView({ block: "center" })) ||
    act(event, "sidebar.up", moveTo(() => rows[index - 1])) ||
    act(event, "sidebar.first", moveTo(() => rows[0])) ||
    act(event, "sidebar.last", moveTo(() => rows[rows.length - 1])) ||
    act(event, "sidebar.parent", moveTo(parent)) ||
    act(event, "sidebar.open", () => {
      if (viewOf(row)) row.click();
    }) ||
    act(event, "sidebar.confirm", () => {
      if (viewOf(row) || row.matches(".empty")) row.click();
    });
}

export function Sidebar({
  devices,
  view,
  onView,
  onPreview,
  appMenu,
  topicMenu,
  workspaceMenu,
  deviceMenu,
  onAddWorkspace,
  onNewTopic,
  onMoveDevice,
  onMoveWorkspace,
  onMoveTopic,
}: Props) {
  const now = useNow(devices.some((device) => device.state?.awake_until_ms !== undefined));
  const aside = useRef<HTMLElement>(null);
  const dragging = useRowDrag(
    () => aside.current?.querySelector<HTMLElement>(".tree") ?? null,
    ({ kind, id, index }: Drop) => {
      if (kind === "device") {
        onMoveDevice(id, index);
        return;
      }
      for (const device of devices) {
        const machineId = device.state?.machine.id;
        for (const workspace of device.state?.workspaces ?? []) {
          if (!machineId) continue;
          if (kind === "workspace" && workspace.id === id) {
            onMoveWorkspace(machineId, id, index);
          } else if (kind === "topic" && workspace.topics.some((topic) => topic.id === id)) {
            onMoveTopic(machineId, workspace.id, id, index);
          }
        }
      }
    },
  );
  const menuAt = (target: Element): MenuGroups => {
    const { machine, topic } = target.closest<HTMLElement>(".row.topic")?.dataset ?? {};
    if (machine && topic) return topicMenu(machine, topic);
    const row = target.closest<HTMLElement>(".row.workspace")?.dataset ?? {};
    if (row.machine && row.workspace) return workspaceMenu(row.machine, row.workspace);
    const { url } = target.closest<HTMLElement>(".row.device")?.dataset ?? {};
    if (url) return deviceMenu(url);
    return target.closest(".row") ? [] : appMenu;
  };
  return (
    <aside
      ref={aside}
      className="side"
      data-tauri-drag-region
      onKeyDown={(event) => onSidebarKey(event, onPreview)}
      {...dragging}
    >
      <RightClickMenu render={<nav className="tree" />} groupsAt={menuAt}>
        {devices.map((device) => {
          const online = isOnline(device);
          const machineId = device.state?.machine.id;
          const name = deviceName(device);
          const refusal = `${name} is offline, so nothing can be created there`;
          const meta = deviceStatus(device, now);
          const pageShown = view?.kind === "device" && view.machineId === machineId;
          return (
            <section key={device.url} data-drag="device" data-drag-id={device.url}>
              {/* Its page says why it's away, so an offline device can be landed on too. */}
              <div
                className={`row device ${online ? "" : "off"} ${pageShown ? "current" : ""}`}
                title={connectionProblem(device)}
                data-nav={machineId ? "" : undefined}
                data-machine={machineId}
                data-url={device.url}
                data-drag-handle="device"
                tabIndex={pageShown ? 0 : -1}
                onClick={() => machineId && onView({ kind: "device", machineId })}
              >
                <span className={`dot ${online ? "" : "off"}`} />
                <span className="name">{name}</span>
                {meta && <span className={meta.alert ? "meta alert" : "meta"}>{meta.text}</span>}
                <button
                  className="add"
                  disabled={!online}
                  tabIndex={-1}
                  title={online ? titled("Add a workspace", "sidebar.add") : refusal}
                  aria-label={`Add a workspace on ${name}`}
                  onClick={(event) => {
                    event.stopPropagation();
                    onAddWorkspace(device);
                  }}
                >
                  <Icon name="add" />
                </button>
              </div>
              {online && device.state?.workspaces.length === 0 && (
                <button
                  className="row empty"
                  data-nav
                  tabIndex={-1}
                  onClick={() => onAddWorkspace(device)}
                >
                  <Icon name="add" />
                  <span className="name">Add a workspace</span>
                </button>
              )}
              {device.state?.workspaces.map((workspace) => {
                const shown =
                  view?.kind === "workspace" &&
                  view.machineId === machineId &&
                  view.workspaceId === workspace.id;
                const newTopicShown =
                  view?.kind === "new_topic" &&
                  view.machineId === machineId &&
                  view.workspaceId === workspace.id;
                return (
                <div
                  key={workspace.id}
                  data-drag={online ? "workspace" : undefined}
                  data-drag-id={workspace.id}
                >
                  <div
                    className={`row workspace ${shown ? "current" : ""}`}
                    title={workspace.path}
                    data-nav={online ? "" : undefined}
                    data-machine={machineId}
                    data-workspace={workspace.id}
                    data-drag-handle="workspace"
                    tabIndex={shown ? 0 : -1}
                    onClick={() =>
                      machineId &&
                      onView({ kind: "workspace", machineId, workspaceId: workspace.id })
                    }
                  >
                    <span className="name">{workspace.name}</span>
                    <button
                      className="add"
                      disabled={!online}
                      tabIndex={-1}
                      title={online ? titled("Create a topic", "sidebar.add") : refusal}
                      aria-label={`Create a topic in ${workspace.name}`}
                      onClick={(event) => {
                        // The row behind it opens the workspace's page.
                        event.stopPropagation();
                        onNewTopic(device, workspace);
                      }}
                    >
                      <Icon name="add" />
                    </button>
                  </div>
                  {online && workspace.topics.length === 0 && (
                    <button
                      className={`row empty ${newTopicShown ? "current" : ""}`}
                      data-nav
                      data-machine={machineId}
                      data-new-topic={workspace.id}
                      tabIndex={newTopicShown ? 0 : -1}
                      onClick={() => onNewTopic(device, workspace)}
                    >
                      <Icon name="add" />
                      <span className="name">Create a topic</span>
                    </button>
                  )}
                  {workspace.topics.map((topic) => {
                    const state = topicState(topic, online);
                    const current =
                      view?.kind === "topic" &&
                      view.machineId === machineId &&
                      view.topicId === topic.id;
                    return (
                      <button
                        key={topic.id}
                        className={`row topic ${state} ${current ? "current" : ""}`}
                        data-nav
                        data-machine={machineId}
                        data-topic={topic.id}
                        data-drag={online ? "topic" : undefined}
                        data-drag-id={topic.id}
                        data-drag-handle="topic"
                        tabIndex={current ? 0 : -1}
                        onClick={() =>
                          machineId && onView({ kind: "topic", machineId, topicId: topic.id })
                        }
                      >
                        <StatusIcon state={state} />
                        <span className="name">{topic.name}</span>
                      </button>
                    );
                  })}
                </div>
                );
              })}
              {device.state?.clones?.map((clone) => {
                const progress = cloneProgress(clone);
                const shown =
                  view?.kind === "clone" && view.machineId === machineId && view.url === clone.url;
                return (
                  <div
                    key={clone.path}
                    className={`row clone ${shown ? "current" : ""}`}
                    title={clone.error ?? clone.url}
                    data-nav={online ? "" : undefined}
                    data-machine={machineId}
                    data-clone={clone.url}
                    tabIndex={shown ? 0 : -1}
                    onClick={() => machineId && onView({ kind: "clone", machineId, url: clone.url })}
                  >
                    <span className="name">{clone.name}</span>
                    <span className={progress.failed ? "meta bad" : "meta"}>{progress.text}</span>
                  </div>
                );
              })}
            </section>
          );
        })}
      </RightClickMenu>
    </aside>
  );
}
