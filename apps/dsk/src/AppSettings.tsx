import { AppearanceSettings } from "./AppearanceSettings";
import { DevicesSettings } from "./DevicesSettings";
import type { Device, NetMember, NetView } from "./engine";
import { useSettings } from "./keybinds";
import { KeybindSettings } from "./KeybindSettings";
import { appSections, sectionOf } from "./settingsNav";
import { SettingsGroupBox, SettingsLayout, type SettingsNav } from "./ui/SettingsPage";

/** This app's settings. Most sections are a page of rows from the settings crate, sorted by
 * what they're about. Keybinds and nets have screens of their own. */
export function AppSettings({
  section: shown,
  nav,
  devices,
  nets,
  onCreateNet,
  onJoinNet,
  onAddDevice,
  onRemove,
  onOpenDevice,
}: {
  section: string;
  nav: SettingsNav;
  devices: Device[];
  nets: NetView[];
  onCreateNet: (() => void) | undefined;
  onJoinNet: (() => void) | undefined;
  onAddDevice: (net: NetView) => (() => void) | undefined;
  onRemove: (net: NetView, member: NetMember) => void;
  onOpenDevice: (device: Device) => void;
}) {
  const settings = useSettings();
  // Until the settings arrive there are no pages to choose between, and nothing to show.
  const section = settings ? sectionOf(appSections(settings.appearance.pages), shown).id : shown;
  return (
    <SettingsLayout nav={nav} current={{ kind: "app_settings", section }}>
      {section === "keybinds" ? (
        <KeybindSettings />
      ) : section === "devices" ? (
        <DevicesSettings
          devices={devices}
          nets={nets}
          onCreateNet={onCreateNet}
          onJoinNet={onJoinNet}
          onAddDevice={onAddDevice}
          onRemove={onRemove}
          onOpen={onOpenDevice}
        />
      ) : (
        // A page keeps its own cursor, so each one starts at its top.
        <AppearanceSettings key={section} page={section}>
          {section === "general" && settings && (
            <SettingsGroupBox title="Settings file">
              <p className="settings-file code">{settings.path}</p>
            </SettingsGroupBox>
          )}
        </AppearanceSettings>
      )}
    </SettingsLayout>
  );
}
