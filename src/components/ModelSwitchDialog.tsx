import type { ModelSwitch } from "../hooks/useKernel";
import { formatTokens } from "../lib/config";

/** Kit asks before switching to a model the transcript may not fit in. */
export function ModelSwitchDialog({
  pending,
  busy,
  onResolve,
}: {
  pending: ModelSwitch;
  busy: boolean;
  onResolve: (action: "continue" | "compact" | "cancel") => void;
}) {
  const { guarded_tokens: tokens, target_window: window } = pending.warning;
  return (
    <div className="gate model-switch" role="alertdialog" aria-label="Confirm model switch">
      <span className="cap">Model switch</span>
      <p className="question-message">
        This transcript may not fit: about {tokens} tokens, against a{" "}
        {formatTokens(window)} window for the new model.
      </p>
      <div className="gate-actions">
        <button autoFocus disabled={busy} onClick={() => onResolve("cancel")}>
          Cancel
        </button>
        <button disabled={busy} onClick={() => onResolve("compact")}>
          {busy ? "Working…" : "Compact, then switch"}
        </button>
        <button disabled={busy} onClick={() => onResolve("continue")}>
          Continue anyway
        </button>
      </div>
    </div>
  );
}
