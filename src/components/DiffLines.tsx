import type { DiffLine } from "../lib/diff";

export function DiffLines({ lines }: { lines: DiffLine[] }) {
  if (!lines.length) return <p className="muted pad">No changes.</p>;
  return (
    <div className="diff-lines">
      {lines.map((line, i) =>
        line.type === "gap" ? (
          <div key={i} className="gap">
            <span />
            <span />
            <span>
              {line.hidden} unchanged line{line.hidden === 1 ? "" : "s"}
            </span>
          </div>
        ) : (
          <div key={i} className={line.type}>
            <em>{line.line}</em>
            <b>{line.type === "add" ? "+" : line.type === "del" ? "−" : ""}</b>
            <span>{line.text}</span>
          </div>
        ),
      )}
    </div>
  );
}
