import type { ReactNode } from "react";
import type { Device, NetMember, NetView } from "./engine";
import { connectionProblem, isOnline } from "./model";
import { isLoopback } from "./pathInput";
import { Icon } from "./ui/Icon";
import { MenuButton } from "./ui/Menu";
import { SettingRow, SettingsGroupBox, SettingsPage } from "./ui/SettingsPage";

function status(device: Device): string {
  switch (device.connection.state) {
    case "connecting":
      return "Connecting";
    case "online":
      return device.connection.stalled ? "Not responding" : "Online";
    case "offline":
      return "Offline";
    case "asleep":
      return "Asleep";
    case "not_on_tailnet":
      return "On another tailnet";
    case "incompatible":
      return "Needs an update";
  }
}

/** The device a member's daemon is, as this app reaches it: this machine's over loopback, the
 * others by their key. */
export function memberDevice(devices: Device[], net: NetView, member: NetMember): Device | undefined {
  if (net.machine && member.key === net.key) return devices.find((d) => isLoopback(d.url));
  return devices.find((d) => d.url === `net://${member.key}`);
}

/** Every net this app is in, with its members, and this machine's own daemon while it's in
 * none. Each daemon's own settings are a click away. */
export function DevicesSettings({
  devices,
  nets,
  onCreateNet,
  onJoinNet,
  onAddDevice,
  onRemove,
  onOpen,
}: {
  devices: Device[];
  nets: NetView[];
  /** Undefined unless this machine's daemon is reachable and in no net. */
  onCreateNet: (() => void) | undefined;
  /** Undefined once this machine's daemon is in a net, since it's in only one. */
  onJoinNet: (() => void) | undefined;
  /** Undefined for a net none of whose daemons is online. */
  onAddDevice: (net: NetView) => (() => void) | undefined;
  onRemove: (net: NetView, member: NetMember) => void;
  onOpen: (device: Device) => void;
}) {
  const local = devices.find((d) => isLoopback(d.url));
  const problem = local?.state?.net?.problem;

  const row = (device: Device, label: string, meta: string, menu?: ReactNode) => (
    <SettingRow
      key={device.url}
      label={label}
      detail={connectionProblem(device)}
      meta={<span className="meta">{meta}</span>}
      quiet={menu}
    >
      <button
        className="button small"
        disabled={!isOnline(device) || device.state === null}
        onClick={() => onOpen(device)}
      >
        Settings
      </button>
    </SettingRow>
  );

  return (
    <SettingsPage>
      {(nets.length === 0 || (local && !local.state?.net)) && (
        <SettingsGroupBox
          title={local ? "This machine" : "Nets"}
          actions={
            <>
              {onJoinNet && (
                <button className="button" onClick={onJoinNet}>
                  Join a net
                </button>
              )}
              {onCreateNet && (
                <button className="button primary" onClick={onCreateNet}>
                  Start a net
                </button>
              )}
            </>
          }
        >
          {local && row(local, local.state?.machine.name ?? local.url, `Not in a net, ${status(local)}`)}
          {!local && <p className="settings-note">Not in a net</p>}
        </SettingsGroupBox>
      )}
      {nets.map((net) => {
        const add = onAddDevice(net);
        return (
          <SettingsGroupBox
            key={net.id}
            title={`Net on ${net.domain}`}
            actions={
              <button className="button primary" disabled={!add} onClick={add}>
                Add a device
              </button>
            }
          >
            {net.machine && problem && <p className="settings-note">Members can't reach this machine: {problem}</p>}
            {net.members.map((member) => {
              const self = member.key === net.key;
              const device = member.address === undefined ? undefined : memberDevice(devices, net, member);
              const where = self ? (net.machine ? "This machine" : "This app") : undefined;
              const menu = (
                <MenuButton
                  label={`Actions for ${member.name}`}
                  className="icon-button"
                  groups={[
                    [
                      {
                        id: "remove",
                        label: self ? "Leave the net" : "Remove from the net",
                        run: () => onRemove(net, member),
                      },
                    ],
                  ]}
                >
                  <Icon name="more" />
                </MenuButton>
              );
              if (device) {
                const meta = where ? `${where}, ${status(device)}` : status(device);
                return row(device, member.name, meta, menu);
              }
              return (
                <SettingRow
                  key={member.key}
                  label={member.name}
                  meta={<span className="meta">{where ?? "No daemon"}</span>}
                  quiet={menu}
                />
              );
            })}
          </SettingsGroupBox>
        );
      })}
    </SettingsPage>
  );
}
