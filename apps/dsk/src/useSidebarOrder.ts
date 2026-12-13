import { useEffect, useMemo, useState } from "react";
import { type Command, type Device, request } from "./engine";
import {
  arrange,
  loadDeviceOrder,
  moved,
  type Pending,
  saveDeviceOrder,
  stillPending,
  topicsKey,
  workspacesKey,
} from "./order";

export interface SidebarOrder {
  /** Every device in the sidebar's order, moves on their way to a daemon included. */
  devices: Device[];
  moveDevice: (url: string, index: number) => void;
  /** Settles once the daemon has the move. Until then it shows as done, and a failure puts it
   * back. */
  moveWorkspace: (machineId: string, workspaceId: string, index: number) => Promise<void>;
  moveTopic: (machineId: string, workspaceId: string, topicId: string, index: number) => Promise<void>;
}

/** Puts `raw`, the engine's devices, in the order the sidebar shows, and moves things in it.
 * A move shows straight away, so a dropped row lands where it was dropped instead of jumping
 * back until a faraway daemon answers. */
export function useSidebarOrder(raw: Device[]): SidebarOrder {
  const [deviceOrder, setDeviceOrder] = useState<string[]>(loadDeviceOrder);
  const [pending, setPending] = useState<Pending>(new Map());
  useEffect(() => setPending((now) => stillPending(raw, now)), [raw]);
  const devices = useMemo(() => arrange(raw, deviceOrder, pending), [raw, deviceOrder, pending]);

  const send = (key: string, order: string[], machineId: string, sent: Command) => {
    setPending((now) => new Map(now).set(key, order));
    return request(machineId, sent).then(
      () => {},
      (reason: unknown) => {
        setPending((now) => {
          const next = new Map(now);
          next.delete(key);
          return next;
        });
        throw reason;
      },
    );
  };

  return {
    devices,
    moveDevice: (url, index) => {
      const order = moved(
        devices.map((device) => device.url),
        url,
        index,
      );
      saveDeviceOrder(order);
      setDeviceOrder(order);
    },
    moveWorkspace: (machineId, workspaceId, index) => {
      const workspaces = devices.find((d) => d.state?.machine.id === machineId)?.state?.workspaces ?? [];
      const order = moved(
        workspaces.map((workspace) => workspace.id),
        workspaceId,
        index,
      );
      return send(workspacesKey(machineId), order, machineId, {
        command: "reorder_workspace",
        workspace_id: workspaceId,
        index,
      });
    },
    moveTopic: (machineId, workspaceId, topicId, index) => {
      const topics =
        devices
          .find((d) => d.state?.machine.id === machineId)
          ?.state?.workspaces.find((w) => w.id === workspaceId)?.topics ?? [];
      const order = moved(
        topics.map((topic) => topic.id),
        topicId,
        index,
      );
      return send(topicsKey(workspaceId), order, machineId, {
        command: "reorder_topic",
        topic_id: topicId,
        index,
      });
    },
  };
}
