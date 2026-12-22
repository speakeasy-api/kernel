import { ExpandableImage } from "./ExpandableImage";
import { useEffect, useState } from "react";

let nextId = 0;
let activeTheme: "default" | "dark" | undefined;

async function renderDiagram(source: string) {
  const { default: mermaid } = await import("mermaid");
  const theme = document.documentElement.dataset.theme === "light" ? "default" : "dark";
  if (theme !== activeTheme) {
    mermaid.initialize({
      theme,
      startOnLoad: false,
      securityLevel: "strict",
      suppressErrorRendering: true,
      htmlLabels: false,
    });
    activeTheme = theme;
  }
  const { svg } = await mermaid.render(`kernel-mermaid-${++nextId}`, source);
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

export function MermaidDiagram({ source }: { source: string }) {
  const [image, setImage] = useState<{ source: string; url: string }>();

  useEffect(() => {
    let timer: number;
    let revision = 0;
    // Wait for a pause in streaming before parsing a potentially incomplete fence.
    function schedule() {
      const current = ++revision;
      window.clearTimeout(timer);
      timer = window.setTimeout(async () => {
        try {
          const url = await renderDiagram(source);
          if (current === revision) setImage({ source, url });
        } catch {
          if (current === revision) setImage(undefined);
        }
      }, 200);
    }
    const observer = new MutationObserver(schedule);
    observer.observe(document.documentElement, { attributeFilter: ["data-theme"] });
    schedule();
    return () => {
      revision++;
      window.clearTimeout(timer);
      observer.disconnect();
    };
  }, [source]);

  // Keep generated SVG out of the application DOM.
  return image?.source === source ? (
    <ExpandableImage className="mermaid-diagram" src={image.url} alt={source} onError={() => setImage(undefined)} />
  ) : (
    <pre><code className="language-mermaid">{source}</code></pre>
  );
}
