import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { readVisibility, useDiscovery } from "../hooks/useDiscovery";
import type { Harness } from "../lib/acp";
import { harnessId, harnessName, launchPreset } from "../lib/registry";
import { HarnessIcon } from "./HarnessIcon";
import {
  configLabel,
  configSections,
  configValueName,
  type Picker,
} from "../lib/config";

// Long lists (Kit advertises hundreds of models) get a filter field.
const searchThreshold = 10;

function HarnessBar({ current, query, switching, onSwitch }: {
  switching: boolean;
  query: string;
  current: Harness;
  onSwitch?: (target: Harness) => void;
}) {
  const { choices, checking, failed, refresh } = useDiscovery();
  const enabled = readVisibility();
  const id = harnessId(current);
  const tabs = choices.filter(choice =>
    choice.id === id || (choice.executable && enabled.includes(choice.id)),
  );
  const count = tabs.length + (id ? 0 : 1);
  const needle = query.trim().toLowerCase();
  const message = checking ? "Checking harnesses…"
    : count === 1 ? "No other enabled harnesses installed."
    : !onSwitch && !switching ? "Finish editing or remove attachments to switch."
    : null;
  return (
    <div
      className="picker-harnesses"
      data-layout={count >= 5 ? "rail" : count === 4 ? "four" : "compact"}
      role="group"
      aria-label="Harness"
      aria-busy={switching}
    >
      <div>
        {!id && <span aria-current="true"><HarnessIcon harness={current} />{harnessName(current)}</span>}
        {tabs.map((choice) => (
          <button
            key={choice.id}
            type="button"
            aria-current={choice.id === id ? "true" : undefined}
            disabled={choice.id === id || switching || !onSwitch}
            data-match={choice.name.toLowerCase().includes(needle)}
            title={choice.id === id ? undefined : "draft" in current && current.draft
              ? `Switch to ${choice.name}`
              : `Open a separate ${choice.name} chat in this workspace`}
            onClick={() => onSwitch?.({
              ...launchPreset(choice, current.cwd),
              additionalDirectories: current.additionalDirectories,
            })}
          >
            <HarnessIcon harness={choice.id} />{choice.name}
          </button>
        ))}
      </div>
      {failed ? (
        <button type="button" onClick={refresh}>Discovery failed · Retry</button>
      ) : message && <small>{message}</small>}
    </div>
  );
}

export function ConfigPicker({
  picker,
  harness,
  onSwitchHarness,
  switching = false,
  disabled,
  openSignal,
  canSaveDefault,
  onSelect,
}: {
  picker?: Picker;
  harness?: Harness;
  switching?: boolean;
  onSwitchHarness?: (target: Harness) => void;
  disabled: boolean;
  /** Changes when a command such as `/model` asks this picker to open. */
  openSignal?: number;
  canSaveDefault: boolean;
  onSelect?: (value: string, saveDefault: boolean) => void;
}) {
  const [open, setOpen] = useState(false);
  const [saveDefault, setSaveDefault] = useState(false);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (openSignal) setOpen(true);
  }, [openSignal]);
  const sections = useMemo(() => picker ? configSections(picker) : [], [picker]);
  const total = sections.reduce((sum, s) => sum + s.options.length, 0);
  const searchLabel = harness
    ? "Search models and harnesses"
    : picker && total > searchThreshold ? `Filter ${total} ${configLabel(picker).toLowerCase()}s` : undefined;

  const visible = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle || (harness && harnessName(harness).toLowerCase().includes(needle))) return sections;
    return sections
      .map((section) => ({
        ...section,
        options: section.options.filter((option) =>
          `${section.name ?? ""} ${option.name} ${option.value}`
            .toLowerCase()
            .includes(needle),
        ),
      }))
      .filter((section) => section.options.length);
  }, [sections, query, harness]);
  const flat = visible.flatMap((section) => section.options);

  const harnessKey = harness && (harnessId(harness) ?? harness.executable);
  useLayoutEffect(() => {
    setSaveDefault(false);
    search.current?.focus({ preventScroll: true });
    if (list.current) list.current.scrollTop = 0;
  }, [harnessKey]);

  useLayoutEffect(() => {
    if (!open) {
      setQuery("");
      setSaveDefault(false);
      return;
    }
    if (!searchLabel && !query) list.current?.focus();
    const current = flat.findIndex((o) => o.value === picker?.currentValue);
    setIndex(current >= 0 && !query ? current : 0);
  }, [open, query, harnessKey, picker?.currentValue, switching]);

  useEffect(() => {
    list.current
      ?.querySelector<HTMLElement>(`[data-index="${index}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [index, open, harnessKey, switching]);

  useEffect(() => {
    if (!open) return;
    const close = (event: MouseEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", close);
    return () => document.removeEventListener("mousedown", close);
  }, [open]);

  function choose(value: string) {
    if (disabled) return;
    setOpen(false);
    setQuery("");
    if (value !== picker?.currentValue || saveDefault) onSelect?.(value, saveDefault);
    setSaveDefault(false);
  }

  function onKeyDown(event: React.KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
    } else if ((event.target as HTMLElement).closest(".picker-harnesses")) {
      return;
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      setIndex((i) => Math.max(0, Math.min(flat.length - 1, i + 1)));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setIndex((i) => Math.max(0, i - 1));
    } else if (event.key === "Tab" && !event.shiftKey && canSaveDefault) {
      event.preventDefault();
      setSaveDefault((value) => !value);
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (flat[index]) choose(flat[index].value);
      else root.current?.querySelector<HTMLButtonElement>('.picker-harnesses button[data-match="true"]:enabled')?.focus();
    }
  }

  let position = 0;
  return (
    <div className="picker" ref={root} onKeyDown={open ? onKeyDown : undefined}>
      <button
        type="button"
        className="picker-trigger"
        disabled={disabled}
        aria-haspopup="dialog"
        aria-expanded={open}
        title={harness ? `${harnessName(harness)} · Switch harness${picker ? " or model" : ""}` : picker?.description ?? picker?.name}
        onClick={() => setOpen((value) => !value)}
      >
        {harness ? <HarnessIcon harness={harness} /> : <span className="picker-label">{picker && configLabel(picker)}</span>}
        <span className="picker-value">{picker ? configValueName(picker) : harness && harnessName(harness)}</span>
        <span className="picker-caret" aria-hidden>
          ⌄
        </span>
      </button>
      {open && (
        <div className="picker-menu" role="dialog" aria-label={picker?.name ?? "Switch harness"}>
          {harness && (
            <HarnessBar current={harness} query={query} switching={switching}
              onSwitch={disabled ? undefined : onSwitchHarness} />
          )}
          {searchLabel && (
            <input
              ref={search}
              autoFocus
              className="picker-search"
              value={query}
              placeholder={searchLabel}
              aria-label={searchLabel}
              onChange={(event) => setQuery(event.target.value)}
            />
          )}
          {(picker || harness) && <div
            className="picker-list"
            role="listbox"
            ref={list}
            tabIndex={searchLabel ? -1 : 0}
          >
            {visible.map((section, s) => (
              <div key={s} role="group" aria-label={section.name}>
                {section.name && visible.length > 1 && (
                  <div className="cap picker-group">{section.name}</div>
                )}
                {section.options.map((option) => {
                  const i = position++;
                  return (
                    <button
                      type="button"
                      key={option.value}
                      role="option"
                      disabled={disabled}
                      data-index={i}
                      aria-selected={option.value === picker?.currentValue}
                      className={i === index ? "active" : undefined}
                      onMouseEnter={() => setIndex(i)}
                      onClick={() => choose(option.value)}
                    >
                      <span>{option.name}</span>
                      {option.description && <small>{option.description}</small>}
                      {option.value === picker?.currentValue && <i aria-hidden>✓</i>}
                    </button>
                  );
                })}
              </div>
            ))}
            {switching && !picker && <p className="hint pad" role="status">Loading models…</p>}
            {!switching && !picker && harness && <p className="hint pad">No models available in {harnessName(harness)}.</p>}
            {picker && !flat.length && <p className="hint pad">{harness ? `No matching models in ${harnessName(harness)}.` : "No matches."}</p>}
          </div>}
          {canSaveDefault && (
            <label className="picker-default">
              <input
                type="checkbox"
                checked={saveDefault}
                onChange={(event) => setSaveDefault(event.target.checked)}
              />
              Save as default <kbd>tab</kbd>
            </label>
          )}
        </div>
      )}
    </div>
  );
}
