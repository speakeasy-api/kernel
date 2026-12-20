import { useEffect, useRef, useState, type ReactNode } from "react";

/** Both rows share a single radio group, but scroll independently. */
export function ChoiceRail({ title, actions, children }: {
  title: string;
  actions: ReactNode;
  children: ReactNode;
}) {
  const rail = useRef<HTMLDivElement>(null);
  const [back, setBack] = useState(false);
  const [forward, setForward] = useState(false);

  useEffect(() => {
    const row = rail.current!;
    function measure() {
      setBack(row.scrollLeft > 1);
      setForward(row.scrollLeft + row.clientWidth < row.scrollWidth - 1);
    }
    const observer = new ResizeObserver(measure);
    observer.observe(row);
    observer.observe(row.firstElementChild!);
    row.addEventListener("scroll", measure);
    return () => {
      observer.disconnect();
      row.removeEventListener("scroll", measure);
    };
  }, []);

  function move(direction: number) {
    const row = rail.current!;
    row.scrollBy({ left: direction * row.clientWidth * 0.8 });
  }

  return (
    <>
      <div className="harness-toolbar">
        <span className="cap">{title}</span>
        {actions}
        {(back || forward) && (
          <span className="rail-arrows">
            <button type="button" aria-label={"Previous " + title} disabled={!back} onClick={() => move(-1)}>←</button>
            <button type="button" aria-label={"Next " + title} disabled={!forward} onClick={() => move(1)}>→</button>
          </span>
        )}
      </div>
      <div className="choice-rail" ref={rail} onFocus={(event) => {
        event.target.closest("label")?.scrollIntoView({ block: "nearest", inline: "nearest" });
      }}>
        <div>{children}</div>
      </div>
    </>
  );
}
