import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent } from "react";
import { createPortal } from "react-dom";

interface ImageProps {
  src: string;
  alt: string;
  className: string;
  onError: () => void;
}

export function ExpandableImage(props: ImageProps) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        className="image-trigger"
        aria-label={`Expand ${props.alt || "image"}`}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          setOpen(true);
        }}
      >
        <img {...props} />
      </button>
      {open && <ImageViewer src={props.src} alt={props.alt} close={() => setOpen(false)} />}
    </>
  );
}

export function ImageViewer({ src, alt, close }: Pick<ImageProps, "src" | "alt"> & { close: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const viewport = useRef<HTMLElement>(null);
  const [ratio, setRatio] = useState(1);
  const [focus, setFocus] = useState<{ x: number; y: number }>();

  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);

  function toggleZoom(event: MouseEvent<HTMLButtonElement>) {
    if (focus) return setFocus(undefined);
    const rect = event.currentTarget.getBoundingClientRect();
    // Keyboard activation zooms around the center.
    setFocus(event.detail === 0 ? { x: 0.5, y: 0.5 } : {
      x: (event.clientX - rect.left) / rect.width,
      y: (event.clientY - rect.top) / rect.height,
    });
  }

  useLayoutEffect(() => {
    const area = viewport.current;
    if (!area || !focus) return;
    // Center the selected point, clamped by the browser at the image edges.
    area.scrollLeft = focus.x * area.scrollWidth - area.clientWidth / 2;
    area.scrollTop = focus.y * area.scrollHeight - area.clientHeight / 2;
  }, [focus]);

  return createPortal(
    <dialog
      className="image-viewer"
      ref={dialog}
      aria-label="Image preview"
      onCancel={event => { event.stopPropagation(); close(); }}
      onKeyDown={(event) => event.stopPropagation()}
      onClick={(event) => {
        event.stopPropagation();
        if (!(event.target as Element).closest("button")) close();
      }}
    >
      <button className="viewer-close" onClick={close}>Close</button>
      <section ref={viewport}>
        <button
          className={focus ? "viewer-image zoomed" : "viewer-image"}
          aria-label={focus ? "Zoom out" : "Zoom in"}
          style={{ width: `calc(min(94cqw, ${94 * ratio}cqh) * ${focus ? 2.5 : 1})` }}
          onClick={toggleZoom}
        >
          <img src={src} alt={alt} onLoad={({ currentTarget }) => {
            setRatio(currentTarget.naturalWidth / currentTarget.naturalHeight);
          }} />
        </button>
      </section>
    </dialog>,
    document.body,
  );
}
