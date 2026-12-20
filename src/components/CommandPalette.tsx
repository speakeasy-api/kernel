import { useEffect, useMemo, useRef, useState } from "react";

export interface PaletteItem {
  id: string;
  group: string;
  label: string;
  detail?: string;
  /** A shortcut or other right-aligned note. */
  hint?: string;
  run: () => void;
}

const limit = 60;

/** ⌘K: every session and every action, filtered by what is typed. */
export function CommandPalette({
  items,
  onClose,
}: {
  items: PaletteItem[];
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const shown = useMemo(() => {
    const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
    const matches = terms.length
      ? items.filter((item) => {
          const text = `${item.group} ${item.label} ${item.detail ?? ""}`.toLowerCase();
          return terms.every((term) => text.includes(term));
        })
      : items;
    return matches.slice(0, limit);
  }, [items, query]);
  const active = Math.min(index, Math.max(0, shown.length - 1));

  useEffect(() => {
    root.current?.querySelector(".active")?.scrollIntoView({ block: "nearest" });
  }, [active]);

  function run(item: PaletteItem) {
    onClose();
    item.run();
  }

  return (
    <div className="dialog-backdrop" onMouseDown={onClose}>
      <div
        className="dialog palette"
        role="dialog"
        aria-label="Command palette"
        ref={root}
        onMouseDown={(event) => event.stopPropagation()}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key === "Escape" || ((event.metaKey || event.ctrlKey) && event.key === "k")) {
            event.preventDefault();
            onClose();
          } else if (event.key === "ArrowDown") {
            event.preventDefault();
            setIndex(Math.min(shown.length - 1, active + 1));
          } else if (event.key === "ArrowUp") {
            event.preventDefault();
            setIndex(Math.max(0, active - 1));
          } else if (event.key === "Enter" && shown[active]) {
            event.preventDefault();
            run(shown[active]);
          }
        }}
      >
        <input
          autoFocus
          className="picker-search"
          placeholder="Search sessions and commands"
          aria-label="Search sessions and commands"
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setIndex(0);
          }}
        />
        <div className="dialog-list" role="listbox">
          {shown.map((item, i) => (
            <div key={item.id}>
              {item.group !== shown[i - 1]?.group && <div className="cap picker-group">{item.group}</div>}
              <button
                role="option"
                aria-selected={i === active}
                className={i === active ? "active" : undefined}
                onMouseMove={() => setIndex(i)}
                onClick={() => run(item)}
              >
                <span>{item.label}</span>
                <small>{item.hint ?? item.detail}</small>
              </button>
            </div>
          ))}
          {!shown.length && <p className="hint pad">Nothing matches.</p>}
        </div>
        <button className="quiet sheet-close" onClick={onClose}>Close</button>
        <p className="hint dialog-hint">↑↓ to move · ↵ to run · esc to close</p>
      </div>
    </div>
  );
}
