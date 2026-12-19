import { useState } from "react";

export function CopyButton({
  text,
  className,
  label = "Copy",
}: {
  text: () => string;
  className?: string;
  label?: string;
}) {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      className={className ? `copy ${className}` : "copy"}
      onClick={(event) => {
        event.stopPropagation();
        void navigator.clipboard.writeText(text()).then(() => {
          setCopied(true);
          setTimeout(() => setCopied(false), 1200);
        });
      }}
    >
      {copied ? "Copied" : label}
    </button>
  );
}
