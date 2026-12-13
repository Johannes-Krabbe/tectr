import { useEffect, useState } from "react";
import {
  type Command,
  type Device,
  errorText,
  type Provider,
  type ProviderCandidate,
  type ProviderModel,
  request,
} from "./engine";
import { act } from "./keybinds";
import { KeepAwakeFor } from "./KeepAwake";
import { McpSettings } from "./McpServers";
import {
  defaultEffort,
  isOnline,
  keepsAwake,
  modelLabel,
  withKeepAwakeToggled,
} from "./model";
import { Icon } from "./ui/Icon";
import { MenuButton } from "./ui/Menu";
import { Choice, Picker } from "./ui/Picker";
import { SettingRow, SettingsGroupBox, Switch } from "./ui/Rows";

/** A candidate, or a provider this daemon no longer knows how to run. */
function rowsOf(candidates: ProviderCandidate[], providers: Provider[]): ProviderCandidate[] {
  const gone = providers
    .filter((provider) => !candidates.some((c) => c.agent === provider.agent))
    .map((provider) => ({
      agent: provider.agent,
      name: provider.name,
      missing: "No longer on this device",
    }));
  return [...candidates, ...gone];
}

function describe(provider: Provider): string {
  const models = provider.models.length === 1 ? "1 model" : `${provider.models.length} models`;
  return provider.version ? `${provider.version}, ${models}` : models;
}

const defaultModelOf = (provider: Provider): ProviderModel | undefined =>
  provider.models.find((m) => m.id === provider.default_model) ?? provider.models[0];

const counted = (count: number, thing: string) =>
  count === 0 ? `Sets no ${thing}s` : `Sets ${count} ${thing}${count === 1 ? "" : "s"}`;

/** Whether the device's daemon.lua sets something, which then can't be changed here. */
const setInConfig = (device: Device, what: string) =>
  device.state?.config?.locked?.includes(what) ?? false;

const SET_IN_CONFIG = "Set in this device's daemon.lua";

/** The settings of one device, on its page. They live on its daemon, so every client sees
 * the same ones. Only an online device has any to change. */
export function DeviceSettings({ device }: { device: Device }) {
  if (!device.state || !isOnline(device)) return null;
  return (
    <>
      <General device={device} />
      <Providers device={device} />
      <McpSettings device={device} />
    </>
  );
}

/** The device's own name and power settings, each changed right in its row, and the
 * daemon.lua that can set them. */
function General({ device }: { device: Device }) {
  const state = device.state;
  const online = isOnline(device);
  const [error, setError] = useState<string | null>(null);
  // What's typed in the name's box, once something is. Until then it shows the name.
  const [name, setName] = useState<string | null>(null);

  if (!state) return null;
  const deviceId = state.machine.id;

  const saveName = () => {
    const typed = name;
    setName(null);
    // Leaving the hostname it shows as it is isn't choosing it, so it can go on following it.
    if (typed === null || typed.trim() === state.machine.name || !online) return;
    setError(null);
    request(deviceId, { command: "rename_machine", name: typed }).catch((reason) =>
      setError(errorText(reason)),
    );
  };

  const toggleKeepAwake = () => {
    if (!online) return;
    setError(null);
    request(deviceId, {
      command: "set_device_settings",
      settings: withKeepAwakeToggled(state),
    }).catch((reason) => setError(errorText(reason)));
  };

  return (
    <SettingsGroupBox title="Device">
      {error && <p className="error page-error">{error}</p>}
      <SettingRow label="Name">
        <input
          className="settings-input"
          value={name ?? state.machine.name}
          disabled={!online || setInConfig(device, "name")}
          title={setInConfig(device, "name") ? SET_IN_CONFIG : undefined}
          aria-label="Device name"
          placeholder="hostname"
          spellCheck={false}
          autoCorrect="off"
          autoCapitalize="off"
          onChange={(event) => setName(event.target.value)}
          // Switching to another app blurs it too, and that isn't being done with it.
          onBlur={() => {
            if (document.hasFocus()) saveName();
          }}
          onKeyDown={(event) => {
            // Done typing hands the keyboard to the row, so the row keys carry on from here.
            // Leaving the box is what saves.
            const box = event.currentTarget;
            const toRow = () => box.closest<HTMLElement>("[data-setting]")?.focus();
            if (act(event, "sheet.submit", toRow)) return;
            act(event, "sheet.cancel", () => {
              setName(null);
              // Reverted first, so the blur that follows has nothing to save.
              requestAnimationFrame(toRow);
            });
          }}
        />
      </SettingRow>
      <SettingRow
        label="Keep awake while agents work"
        // Left turns it off and right on, the way its switch slides.
        onStep={(direction) => {
          if (setInConfig(device, "keep_awake")) return;
          if ((direction > 0) !== keepsAwake(state)) toggleKeepAwake();
        }}
      >
        <Switch
          label="Keep awake while agents work"
          checked={keepsAwake(state)}
          disabled={!online || setInConfig(device, "keep_awake")}
          title={setInConfig(device, "keep_awake") ? SET_IN_CONFIG : undefined}
          onChange={toggleKeepAwake}
        />
      </SettingRow>
      <SettingRow label="Keep awake for a while">
        <KeepAwakeFor device={device} onError={setError} />
      </SettingRow>
      <DaemonConfig device={device} />
    </SettingsGroupBox>
  );
}

/** Where the device's daemon.lua is, and what's wrong with it. That file is only ever edited
 * on its own machine, so this is all that can be done about it from here. */
function DaemonConfig({ device }: { device: Device }) {
  const config = device.state?.config;
  if (!config?.path) return null;
  const problems = config.problems ?? [];
  return (
    <>
      <SettingRow
        label="daemon.lua"
        detail={config.path}
        meta={
          <span className={problems.length > 0 ? "meta alert" : "meta"}>
            {problems.length === 0
              ? counted(config.locked?.length ?? 0, "setting")
              : problems.length === 1
                ? "1 problem"
                : `${problems.length} problems`}
          </span>
        }
      />
      {problems.map((problem) => (
        <p key={problem} className="error page-error">
          {problem}
        </p>
      ))}
    </>
  );
}

/** The agents this device can run, the added ones first. */
function Providers({ device }: { device: Device }) {
  const machineId = device.state?.machine.id;
  const online = isOnline(device);
  const providers = device.state?.providers ?? [];
  const [candidates, setCandidates] = useState<ProviderCandidate[] | null>(null);
  const [busy, setBusy] = useState<Record<string, string>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [checkError, setCheckError] = useState<string | null>(null);

  const all = candidates ? rowsOf(candidates, providers) : [];
  const isAdded = (row: ProviderCandidate) => providers.some((p) => p.agent === row.agent);
  const added = all.filter(isAdded);
  const available = all.filter((row) => !isAdded(row));

  // Checking starts nothing. An agent only starts once it's added.
  useEffect(() => {
    if (!machineId || !online) return;
    let shown = true;
    request(machineId, { command: "detect_providers" })
      .then((output) => {
        if (shown && output.output === "provider_candidates") setCandidates(output.candidates);
      })
      .catch((reason) => {
        if (shown) setCheckError(errorText(reason));
      });
    return () => {
      shown = false;
    };
  }, [machineId, online]);

  const run = async (agent: string, label: string, command: Command) => {
    if (!machineId || busy[agent]) return;
    setBusy((current) => ({ ...current, [agent]: label }));
    setErrors(({ [agent]: _cleared, ...rest }) => rest);
    try {
      await request(machineId, command);
    } catch (reason) {
      setErrors((current) => ({ ...current, [agent]: errorText(reason) }));
    } finally {
      setBusy(({ [agent]: _done, ...rest }) => rest);
    }
  };

  const add = (target: ProviderCandidate) => {
    const has = isAdded(target);
    if (has || !target.missing) {
      void run(target.agent, has ? "Refreshing" : "Adding", { command: "add_provider", agent: target.agent });
    }
  };
  const remove = (target: ProviderCandidate) => {
    if (isAdded(target)) {
      void run(target.agent, "Removing", { command: "remove_provider", agent: target.agent });
    }
  };

  /** A new model may not have the current effort, so it gets one it does have. */
  const setDefaultModel = (target: Provider, id: string) => {
    const chosen = target.models.find((m) => m.id === id);
    const fitting = chosen ? defaultEffort(target, chosen) : undefined;
    void run(target.agent, "Saving", {
      command: "set_provider_defaults",
      agent: target.agent,
      model: id,
      effort: fitting?.id ?? null,
    });
  };

  const setDefaultEffort = (target: Provider, id: string) => {
    void run(target.agent, "Saving", {
      command: "set_provider_defaults",
      agent: target.agent,
      model: defaultModelOf(target)?.id ?? null,
      effort: id,
    });
  };

  const addedRow = (target: ProviderCandidate) => {
    const own = providers.find((p) => p.agent === target.agent);
    if (!own) return null;
    const ownModel = defaultModelOf(own);
    const ownEffort = ownModel ? defaultEffort(own, ownModel) : undefined;
    const doing = busy[target.agent];
    const usable = online && doing === undefined;
    const modelSet = setInConfig(device, `agents.${own.agent}.model`);
    const effortSet = setInConfig(device, `agents.${own.agent}.effort`);
    return (
      <SettingRow
        key={target.agent}
        label={target.name}
        // Left and right go through the default model, as they do through any dropdown's choices.
        onStep={(direction) => {
          const at = own.models.findIndex((m) => m.id === ownModel?.id);
          const next = own.models[at + direction];
          if (usable && !modelSet && next) setDefaultModel(own, next.id);
        }}
        meta={
          <span className="meta">
            {doing ?? (modelSet || effortSet ? `${describe(own)}, defaults in daemon.lua` : describe(own))}
          </span>
        }
        error={errors[target.agent]}
        quiet={
          <MenuButton
            label={`Actions for ${own.name}`}
            className="icon-button"
            disabled={!usable}
            groups={[
              [
                { id: "refresh", label: "Refresh", run: () => add(target) },
                { id: "remove", label: "Remove", run: () => remove(target) },
              ],
            ]}
          >
            <Icon name="more" />
          </MenuButton>
        }
      >
        {ownModel && (
          <ProviderPicker
            label={`Default model for ${own.name}`}
            value={ownModel.id}
            disabled={!usable || modelSet}
            trigger={modelLabel(own, ownModel)}
            choices={own.models.map((m) => ({ value: m.id, label: modelLabel(own, m) }))}
            onChange={(id) => setDefaultModel(own, id)}
          />
        )}
        {ownModel && ownEffort && (
          <ProviderPicker
            label={`Default effort for ${own.name}`}
            value={ownEffort.id}
            disabled={!usable || effortSet}
            trigger={ownEffort.name}
            choices={ownModel.efforts.map((e) => ({ value: e.id, label: e.name }))}
            onChange={(id) => setDefaultEffort(own, id)}
          />
        )}
      </SettingRow>
    );
  };

  const availableRow = (target: ProviderCandidate) => {
    const doing = busy[target.agent];
    return (
      <SettingRow
        key={target.agent}
        label={target.name}
        dim
        meta={doing || target.missing ? <span className="meta">{doing ?? target.missing}</span> : undefined}
        error={errors[target.agent]}
      >
        {!target.missing && (
          <button
            className="button small"
            disabled={!online || doing !== undefined}
            onClick={() => add(target)}
          >
            Add
          </button>
        )}
      </SettingRow>
    );
  };

  // The added ones first, then the ones it could add, dimmed until they are.
  return (
    <SettingsGroupBox title="Agents" count={added.length}>
      {checkError && <p className="error page-error">{checkError}</p>}
      {!candidates && !checkError && <p className="settings-note">Checking this device</p>}
      {candidates && all.length === 0 && <p className="settings-note">No agents found on this device</p>}
      {added.map(addedRow)}
      {available.map(availableRow)}
    </SettingsGroupBox>
  );
}

/** A dropdown of a provider's defaults, which keeps whether it's open to itself. */
function ProviderPicker({
  label,
  value,
  disabled,
  trigger,
  choices,
  onChange,
}: {
  label: string;
  value: string;
  disabled: boolean;
  trigger: string;
  choices: { value: string; label: string }[];
  onChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Picker
      label={label}
      className="picker"
      value={value}
      disabled={disabled}
      open={open}
      onOpenChange={setOpen}
      onChange={onChange}
      trigger={trigger}
    >
      {choices.map((choice) => (
        <Choice key={choice.value} value={choice.value} label={choice.label} />
      ))}
    </Picker>
  );
}

