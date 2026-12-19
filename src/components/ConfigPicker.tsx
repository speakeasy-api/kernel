import { useEffect, useMemo, useRef, useState } from "react";
import {
  configLabel,
  configSections,
  configValueName,
  type Picker,
} from "../lib/config";

// Long lists (Kit advertises hundreds of models) get a filter field.
const searchThreshold = 10;

export function ConfigPicker({
  picker,
  disabled,
  openSignal,
  canSaveDefault,
  onSelect,
}: {
  picker: Picker;
  disabled: boolean;
  /** Changes when a command such as `/model` asks this picker to open. */
  openSignal?: number;
  canSaveDefault: boolean;
  onSelect: (value: string, saveDefault: boolean) => void;
}) {
  const [open, setOpen] = useState(false);
  const [saveDefault, setSaveDefault] = useState(false);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (openSignal) setOpen(true);
  }, [openSignal]);
  const sections = useMemo(() => configSections(picker), [picker]);
  const total = sections.reduce((sum, s) => sum + s.options.length, 0);
  const searchable = total > searchThreshold;

  const visible = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return sections;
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
  }, [sections, query]);
  const flat = visible.flatMap((section) => section.options);

  useEffect(() => {
    if (!open) return;
    const current = flat.findIndex((o) => o.value === picker.currentValue);
    setIndex(current >= 0 && !query ? current : 0);
    // Only on open and filter changes; keyboard movement owns the index after.
  }, [open, query]);

  useEffect(() => {
    list.current
      ?.querySelector<HTMLElement>(`[data-index="${index}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [index, open]);

  useEffect(() => {
    if (!open) return;
    const close = (event: MouseEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", close);
    return () => document.removeEventListener("mousedown", close);
  }, [open]);

  function choose(value: string) {
    setOpen(false);
    setQuery("");
    if (value !== picker.currentValue || saveDefault) onSelect(value, saveDefault);
    setSaveDefault(false);
  }

  function onKeyDown(event: React.KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      setIndex((i) => Math.min(flat.length - 1, i + 1));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setIndex((i) => Math.max(0, i - 1));
    } else if (event.key === "Tab" && canSaveDefault) {
      event.preventDefault();
      setSaveDefault((value) => !value);
    } else if (event.key === "Enter" && flat[index]) {
      event.preventDefault();
      choose(flat[index].value);
    }
  }

  let position = 0;
  return (
    <div className="picker" ref={root} onKeyDown={open ? onKeyDown : undefined}>
      <button
        type="button"
        className="picker-trigger"
        disabled={disabled}
        aria-haspopup="listbox"
        aria-expanded={open}
        title={picker.description ?? picker.name}
        onClick={() => setOpen((value) => !value)}
      >
        <span className="picker-label">{configLabel(picker)}</span>
        <span className="picker-value">{configValueName(picker)}</span>
        <span className="picker-caret" aria-hidden>
          ⌄
        </span>
      </button>
      {open && (
        <div className="picker-menu" role="dialog" aria-label={picker.name}>
          {searchable && (
            <input
              autoFocus
              className="picker-search"
              value={query}
              placeholder={`Filter ${total} ${configLabel(picker).toLowerCase()}s`}
              onChange={(event) => setQuery(event.target.value)}
            />
          )}
          <div
            className="picker-list"
            role="listbox"
            ref={list}
            tabIndex={searchable ? -1 : 0}
            autoFocus={!searchable}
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
                      data-index={i}
                      aria-selected={option.value === picker.currentValue}
                      className={i === index ? "active" : undefined}
                      onMouseEnter={() => setIndex(i)}
                      onClick={() => choose(option.value)}
                    >
                      <span>{option.name}</span>
                      {option.description && <small>{option.description}</small>}
                      {option.value === picker.currentValue && <i aria-hidden>✓</i>}
                    </button>
                  );
                })}
              </div>
            ))}
            {!flat.length && <p className="hint pad">No matches.</p>}
          </div>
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
