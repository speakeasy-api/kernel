import type { ReactNode } from "react";

export function ApprovalBolt({ applied = false }: { applied?: boolean }) {
  return (
    <svg viewBox="0 0 16 16" width={applied ? 13 : 16} height={applied ? 13 : 16} fill="currentColor"
      className={applied ? "auto-approved" : undefined} aria-hidden={!applied}
      role={applied ? "img" : undefined}>
      {applied && <title>Auto-approved by Kernel</title>}
      <path d="M9 1 2 9h5l-1 6 8-9H9z" />
    </svg>
  );
}

const paths: Record<string, ReactNode> = {
  monitor: <path d="M1.5 2.5h13v9h-13zM8 11.5v2.5M5 14h6" />,
  phone: <path d="M4 1.5h8v13H4zM7 12h2" />,
  grid: <path d="M2 2h4.5v4.5H2zM9.5 2H14v4.5H9.5zM2 9.5h4.5V14H2zM9.5 9.5H14V14H9.5z" />,
  qr: <path d="M2 2h4v4H2zM10 2h4v4h-4zM2 10h4v4H2zM10 9v2h2v3h2M14 9v2M9 14h1" />,
  refresh: <path d="M14 6a6 6 0 1 0 0 4M14 2v4h-4" />,
  warning: <path d="M8 1.75 15 14H1Z M8 6v3.5m0 1.5v1" strokeLinejoin="round" />,
  error: (
    <>
      <circle cx="8" cy="8" r="6.25" />
      <path d="m5.5 5.5 5 5m0-5-5 5" />
    </>
  ),
  sliders: <path d="M2 5h3m3 0h6M2 11h6m3 0h3M5 3.5h3v3H5zM8 9.5h3v3H8z" />,
  plus: <path d="M8 3v10M3 8h10" />,
  search: (
    <>
      <circle cx="7" cy="7" r="4.5" />
      <path d="M10.5 10.5 14 14" />
    </>
  ),
  sidebar: (
    <>
      <rect x="2" y="3" width="12" height="10" />
      <path d="M6 3v10" />
    </>
  ),
  panel: (
    <>
      <rect x="2" y="3" width="12" height="10" />
      <path d="M10 3v10" />
    </>
  ),
  pencil: <path d="m3 13 1-3.5L10.5 3 13 5.5 6.5 12z" />,
  fork: (
    <>
      <circle cx="4.5" cy="4" r="1.5" />
      <circle cx="11.5" cy="4" r="1.5" />
      <circle cx="8" cy="12.5" r="1.5" />
      <path d="M4.5 5.5V7c0 1 .8 1.5 1.5 1.5h4c.7 0 1.5-.5 1.5-1.5V5.5M8 8.5V11" />
    </>
  ),
  archive: <path d="M2 2.5h12v3H2zM3 5.5V13h10V5.5M6.5 8h3" />,
  trash: <path d="M3 4.5h10M6 4.5V3h4v1.5M4.5 4.5 5 13h6l.5-8.5" />,
  x: <path d="m4 4 8 8M12 4l-8 8" />,
  up: <path d="M8 13V3M4 7l4-4 4 4" />,
  down: <path d="M8 3v10M4 9l4 4 4-4" />,
  stop: <rect x="4.5" y="4.5" width="7" height="7" fill="currentColor" />,
  check: <path d="m3 8.5 3.5 3.5L13 5" />,
  chevron: <path d="m6 4 4 4-4 4" />,
  copy: (
    <>
      <rect x="5.5" y="5.5" width="8" height="8" />
      <path d="M10.5 5.5v-3h-8v8h3" />
    </>
  ),
  folder: <path d="M2 4.5h4L7.5 6H14v7H2z" />,
};

export type IconName = keyof typeof paths;

export function Icon({ name, size = 16 }: { name: IconName; size?: number }) {
  return (
    <svg
      className="icon-svg"
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.25"
      aria-hidden
    >
      {paths[name]}
    </svg>
  );
}
