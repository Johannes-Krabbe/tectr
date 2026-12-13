// The pieces of a page of rows, like a device's or a workspace's: titled groups of rows, each
// with what it is on the left and what changes it on the right, which the keyboard moves through.

import { type KeyboardEvent as ReactKeyboardEvent, type ReactNode, useState } from "react";
import { act } from "../keybinds";

/** A list that's one stop for Tab, like a native list, whose items the page's row keys move
 * through. The item that last had focus is the one Tab comes back to. */
export function useRovingList(count: number) {
  const [at, setAt] = useState(0);
  const current = Math.max(Math.min(at, count - 1), 0);
  return {
    current,
    /** Spread on each item, in order. */
    item: (index: number) => ({
      tabIndex: index === current ? 0 : -1,
      "data-roving": "",
      onFocus: () => setAt(index),
    }),
  };
}

/** A press on something drawn inside this element. Dropdowns and sheets are drawn elsewhere on
 * the page, but their keys still come up through React's tree, and they're theirs. */
const pressedInside = (event: ReactKeyboardEvent<HTMLElement>) =>
  event.target instanceof Node && event.currentTarget.contains(event.target);

/** The control Enter presses for a row: the first that isn't its reset button or one of the
 * controls that only show on hover. A text field takes the keyboard instead. */
function activateRow(row: HTMLElement) {
  // A row that's a button itself, like a topic, is pressed.
  if (row instanceof HTMLButtonElement) {
    row.click();
    return;
  }
  const control = [
    ...row.querySelectorAll<HTMLElement>(
      ".setting-line input, .setting-line [role=switch], .setting-line [role=combobox], .setting-line [role=spinbutton], .setting-line button",
    ),
  ].find((element) => !element.closest(".reset, .setting-quiet") && !element.matches(":disabled"));
  // With nothing else to press, the row's menu has what it offers.
  const menu = row.querySelector<HTMLElement>(".setting-quiet [aria-haspopup]:not(:disabled)");
  if (!control) {
    menu?.click();
    return;
  }
  if (control instanceof HTMLInputElement || control.matches("[role=spinbutton]")) control.focus();
  else control.click();
}

/** The keys of a page of rows, for the element that holds them: up and down go from row to row.
 * What a row does with the other keys is its own, in `SettingRow`. A device's page and a
 * workspace's page both move this way. */
export function onRowKeys(event: ReactKeyboardEvent<HTMLElement>) {
  if (!pressedInside(event)) return;
  const rows = [...event.currentTarget.querySelectorAll<HTMLElement>("[data-setting]")];
  const index = rows.findIndex((row) => row.contains(document.activeElement));
  const go = (to: number) => () => rows[Math.max(Math.min(to, rows.length - 1), 0)]?.focus();
  act(event, "rows.up", go(index === -1 ? 0 : index - 1)) ||
    act(event, "rows.down", go(index + 1)) ||
    act(event, "rows.first", go(0)) ||
    act(event, "rows.last", go(rows.length - 1));
}

/** The top of a page: its name, a line of what it is, and its menu at the end. */
export function PageHead({
  title,
  sub,
  actions,
}: {
  title: string;
  sub?: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <header className="page-head">
      <div className="page-heading">
        <h1 className="page-title">{title}</h1>
        {sub && <p className="page-sub">{sub}</p>}
      </div>
      {actions}
    </header>
  );
}

/** A titled part of a page, like a device's workspaces or its agents, under a rule, with what
 * applies to all of it, like Add, at the end of its heading. Every section of every page has
 * this one heading, so the pages read alike. */
export function PageSection({
  title,
  count,
  actions,
  children,
}: {
  title: string;
  /** How many there are, when the section is a list. Zero says nothing. */
  count?: number;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="page-section">
      <div className="page-section-head">
        <h2 className="page-section-title">{title}</h2>
        {count !== undefined && count > 0 && <span className="page-count">{count}</span>}
        {actions && <span className="page-section-actions">{actions}</span>}
      </div>
      {children}
    </section>
  );
}

/** A section that is only rows. */
export function SettingsGroupBox({
  title,
  count,
  actions,
  children,
}: {
  title: string;
  count?: number;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <PageSection title={title} count={count} actions={actions}>
      <div className="settings-rows">{children}</div>
    </PageSection>
  );
}

/** One row: what it is on the left, and what changes it on the right, where it can be used
 * straight away. `quiet` holds controls that only show while the row is pointed at or has focus,
 * like its menu, at the end of the row. They stay in the Tab order, and show once Tab reaches
 * them. With the keyboard on the row, left and right go through its values with `onStep`, and
 * Enter does what clicking its control does. */
export function SettingRow({
  label,
  detail,
  meta,
  nested,
  dim,
  quiet,
  error,
  onStep,
  children,
}: {
  label: ReactNode;
  /** A second line of what it is, in code type, such as the command a server runs. */
  detail?: ReactNode;
  meta?: ReactNode;
  /** Belongs to the row above it, like a server's profile. */
  nested?: boolean;
  /** Turned off, or otherwise not in use. */
  dim?: boolean;
  quiet?: ReactNode;
  /** What the last thing tried on this row couldn't do. */
  error?: string;
  /** The previous or next value, for a row whose value goes in steps or through choices. */
  onStep?: (direction: -1 | 1) => void;
  children?: ReactNode;
}) {
  return (
    <div
      className={`setting ${nested ? "nested" : ""} ${dim ? "dim" : ""}`}
      // Reached by the page's keys rather than by Tab, which goes through the controls.
      tabIndex={-1}
      data-setting=""
      onKeyDown={(event) => {
        if (!pressedInside(event)) return;
        const row = event.currentTarget;
        if (onStep && act(event, "rows.decrease", () => onStep(-1))) return;
        if (onStep && act(event, "rows.increase", () => onStep(1))) return;
        act(event, "rows.edit", () => activateRow(row));
      }}
    >
      <div className="setting-line">
        <span className="setting-label">
          <span className="name">{label}</span>
          {detail && <span className="setting-detail code">{detail}</span>}
        </span>
        {meta}
        {children}
        {quiet && <span className="setting-quiet">{quiet}</span>}
      </div>
      {error && <p className="setting-error">{error}</p>}
    </div>
  );
}

/** On or off, pressed with a click, Space or Enter. */
export function Switch({
  label,
  checked,
  disabled,
  title,
  onChange,
}: {
  label: string;
  checked: boolean;
  disabled?: boolean;
  title?: string;
  onChange: (checked: boolean) => void;
}) {
  return (
    <button
      className="switch"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      title={title}
      disabled={disabled}
      onClick={() => onChange(!checked)}
    />
  );
}
