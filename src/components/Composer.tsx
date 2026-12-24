import { createPortal } from "react-dom";
import { isModel } from "../lib/profiles";
import { useEffect, useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { invoke, machine, remote, scoped } from "../lib/mesh";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import type { Command, Content, Harness, PromptBlock, Usage } from "../lib/acp";
import type { KernelSession } from "../lib/kernel";
import { completionCommands } from "../lib/commands";
import { formatCost, formatTokens, sessionPickers, type Picker } from "../lib/config";
import type { PendingSteer } from "../hooks/useKernel";
import { ConfigPicker } from "./ConfigPicker";
import { SaveProfile } from "./SaveProfile";
import { ApprovalBolt, Icon } from "./Icon";
import { useMachines } from "./Machines";
import "./ForceApproval.css";
import "./ComposerExecution.css";

type Attachment =
  | {
      kind: "image" | "audio";
      key: string;
      name: string;
      mimeType: string;
      data: string;
      size: number;
      uri?: string;
    }
  | { kind: "file"; key: string; name: string; uri: string };

interface Suggestion {
  key: string;
  label: string;
  detail?: string;
  apply: () => void;
}

const imagePattern = /\.(png|jpe?g|gif|webp)$/i;
const audioPattern = /\.(wav|mp3)$/i;
const imageTypes = ["image/png", "image/jpeg", "image/gif", "image/webp"];
const audioTypes = ["audio/wav", "audio/x-wav", "audio/mpeg", "audio/mp3"];
const maxAttachments = 8;
const maxTotalBytes = 20 * 1024 * 1024;
const historyLimit = 100;

function fileUri(path: string) {
  return `file://${path.split("/").map(encodeURIComponent).join("/")}`;
}

function baseName(path: string) {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function readBlob(blob: Blob) {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",")[1] ?? "");
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

function elapsed(ms: number) {
  const seconds = Math.floor(ms / 1000);
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

function historyKey(cwd?: string) {
  return scoped(`kernel.history.v1:${cwd ?? ""}`);
}

function readHistory(cwd?: string): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(historyKey(cwd)) ?? "[]");
    return Array.isArray(value) ? value.filter((h) => typeof h === "string") : [];
  } catch {
    return [];
  }
}

function readDraft(key: string) {
  try {
    return localStorage.getItem(key) ?? "";
  } catch {
    return "";
  }
}

function saveDraft(key: string, text: string) {
  try {
    if (text) localStorage.setItem(key, text);
    else localStorage.removeItem(key);
  } catch {
    // Text remains available in the composer if storage is unavailable.
  }
}

function UsageMeter({ usage }: { usage: Usage }) {
  const fraction =
    usage.used !== undefined && usage.size ? Math.min(1, usage.used / usage.size) : undefined;
  if (fraction === undefined && usage.totalTokens === undefined && !usage.cost) return null;
  const radius = 6;
  const circumference = 2 * Math.PI * radius;
  const title = [
    usage.used !== undefined && usage.size
      ? `Context ${usage.used.toLocaleString()} of ${usage.size.toLocaleString()} tokens (${Math.round((fraction ?? 0) * 100)}%)`
      : undefined,
    usage.totalTokens !== undefined
      ? `${usage.totalTokens.toLocaleString()} tokens this session`
      : undefined,
    usage.cost ? `Cost ${formatCost(usage.cost)}` : undefined,
  ]
    .filter(Boolean)
    .join("\n");
  return (
    <span
      className={fraction !== undefined && fraction > 0.85 ? "usage high" : "usage"}
      title={title}
    >
      {fraction !== undefined && (
        <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden>
          <circle cx="8" cy="8" r={radius} className="track" />
          <circle
            cx="8"
            cy="8"
            r={radius}
            className="fill"
            strokeDasharray={circumference}
            strokeDashoffset={circumference * (1 - fraction)}
          />
        </svg>
      )}
      <span>
        {usage.used !== undefined && usage.size
          ? `${formatTokens(usage.used)} / ${formatTokens(usage.size)}`
          : usage.totalTokens !== undefined
            ? `${formatTokens(usage.totalTokens)} tokens`
            : null}
      </span>
      {usage.cost && <span>{formatCost(usage.cost)}</span>}
    </span>
  );
}

function restoredAttachments(content: Content[]): Attachment[] {
  return content.flatMap<Attachment>(({ type, uri, name, data, mimeType }, index) => {
    const key = "restored:" + index;
    if (type === "resource_link" && uri)
      return [{ kind: "file", key, uri, name: name ?? uri }];
    if ((type === "image" || type === "audio") && data && mimeType)
      return [{ kind: type, key, uri, name: name ?? type, data, mimeType, size: Math.ceil(data.length * 0.75) }];
    return [];
  });
}

function useComposerMenu() {
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);

  useEffect(() => {
    if (!open) return;
    const dismiss = (event: Event) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", dismiss);
    document.addEventListener("focusin", dismiss);
    return () => {
      document.removeEventListener("pointerdown", dismiss);
      document.removeEventListener("focusin", dismiss);
    };
  }, [open]);

  function onKeyDown(event: React.KeyboardEvent) {
    if (open && event.key === "Escape") {
      event.stopPropagation();
      setOpen(false);
      trigger.current?.focus();
    }
  }

  return { root, trigger, open, setOpen, onKeyDown };
}

function ForceApproval({ label, onDisable }: { label: string; onDisable?: () => void }) {
  const { root, trigger, open, setOpen, onKeyDown } = useComposerMenu();
  const title = `Force approve: ${label}`;
  return (
    <div className="force-approval" ref={root} onKeyDown={onKeyDown}>
      <button
        type="button"
        className="picker-trigger"
        ref={trigger}
        aria-label={title}
        title={title}
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        <ApprovalBolt />
        <span>Force approve</span>
      </button>
      {open && (
        <div className="picker-menu force-menu">
          <span className="cap">Force approve all</span>
          <span>{label}</span>
          {onDisable && (
            <button type="button" onClick={() => {
              setOpen(false);
              onDisable();
            }}>
              Turn off
            </button>
          )}
        </div>
      )}
    </div>
  );
}

function HarnessSwitches({ pickers, disabled, onToggle, stacked }: {
  stacked: boolean;
  pickers: Picker[];
  disabled: (picker: Picker) => boolean;
  onToggle: (picker: Picker) => void;
}) {
  const { root, trigger, open, setOpen, onKeyDown } = useComposerMenu();
  const row = useRef<HTMLDivElement>(null);
  const [compact, setCompact] = useState(false);

  // Measure the inline row even when collapsed so resizing works both ways.
  useLayoutEffect(() => {
    if (stacked) return;
    const space = root.current!;
    const inline = row.current!;
    const measure = () => {
      const fits = inline.offsetWidth <= space.clientWidth;
      setCompact(!fits);
      if (fits) setOpen(false);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(space);
    observer.observe(inline);
    return () => observer.disconnect();
  }, [stacked]);

  const switches = pickers.map((picker) => (
    <button
      key={picker.configId}
      type="button"
      role="switch"
      aria-checked={picker.currentValue === true}
      className="picker-trigger"
      title={picker.description ?? picker.name}
      disabled={disabled(picker)}
      onClick={() => onToggle(picker)}
    >
      {picker.name}
      <span className="picker-switch" aria-hidden />
    </button>
  ));
  if (stacked) return <>{switches}</>;
  return (
    <div className="harness-switches" ref={root} onKeyDown={onKeyDown}>
      <div className="switch-space" aria-hidden={compact}>
        <div className="switch-row" ref={row}>{switches}</div>
      </div>
      {compact && (
        <button
          ref={trigger}
          type="button"
          className="icon"
          title="Harness options"
          aria-label="Harness options"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          <Icon name="sliders" />
        </button>
      )}
      {open && <div className="picker-menu switch-menu">{switches}</div>}
    </div>
  );
}

interface Execution {
  host: string;
  onChange: (host: string) => void;
  progress?: string;
  cancel: () => void;
}

function ExecutionPicker({ execution, disabled }: { execution: Execution; disabled: boolean }) {
  const { hosts, online, label } = useMachines();
  const { host, onChange } = execution;
  if (hosts.length === 1 && hosts[0] === host && online(host)) return null;
  const name = label(host);
  return (
    <label className="composer-execution" title={`Run on ${name}`}>
      <Icon name="monitor" size={14} />
      <span>{name}</span>
      <Icon name="chevron" size={10} />
      <select aria-label="Run on" value={host} disabled={disabled} onChange={event => onChange(event.currentTarget.value)}>
        {!hosts.includes(host) && <option value={host} disabled>{name} · Offline</option>}
        {hosts.map(id => (
          <option key={id} value={id} disabled={!online(id)}>
            {label(id)}{!online(id) && " · Offline"}
          </option>
        ))}
      </select>
    </label>
  );
}

interface ComposerProps {
  execution?: Execution;
  connection: KernelSession;
  draftKey: string;
  initialDraft?: string;
  forceLabel?: string;
  onDisableForce?: () => void;
  preview?: Content[];
  harness: Harness;
  sessionKey: string;
  onSwitchHarness: (target: Harness) => void;
  switching?: {
    harness: Harness;
    model?: Picker;
    select: (id: string, value: string) => void;
  };
  status: string;
  locked: boolean;
  localCommands: Command[];
  commands: Command[];
  usage: Usage;
  turnStartedAt?: number;
  pickerSignal?: { category: string; nonce: number };
  editing: PendingSteer | null;
  inputRef: React.RefObject<HTMLTextAreaElement | null>;
  onSend: (blocks: PromptBlock[]) => void | Promise<void | "session-lost">;
  onSteer: (blocks: PromptBlock[]) => Promise<unknown>;
  /** Returns true when the text was a client command and has been handled. */
  onLocal: (text: string) => boolean;
  onCancel: () => void;
  onPick: (picker: Picker, value: string | boolean, saveDefault: boolean) => void;
  onSaveEdit: (id: string, text: string) => Promise<unknown>;
  onEndEdit: () => void;
  searchFiles: (query: string, activation: number) => Promise<string[]>;
  onError: (message: string) => void;
}

export function Composer(props: ComposerProps) {
  // Drafts and attachments belong to one session. Keep the model picker mounted
  // across harness switches and move its portal host into the new toolbar.
  const [modelHost] = useState(() => document.createElement("div"));
  const [hasAttachments, setHasAttachments] = useState(false);
  const { connection, switching, pickerSignal, editing, preview } = props;
  const model = switching ? switching.model
    : connection.configOptions?.find(picker => picker.type === "select" && isModel(picker));
  const canSwitch = !editing && !preview && !hasAttachments;
  return (
    <>
      {createPortal(
        <ConfigPicker
          picker={model}
          harness={switching?.harness ?? props.harness}
          switching={!!switching}
          onSwitchHarness={canSwitch ? props.onSwitchHarness : undefined}
          disabled={!!props.execution?.progress || (switching ? !model : props.locked || props.status === "working" || (!model && !canSwitch))}
          openSignal={pickerSignal?.category === "model" ? pickerSignal.nonce : undefined}
          canSaveDefault={!switching && !!model && connection.features.saveDefaults}
          onSelect={(value, saveDefault) => {
            if (!model) return;
            if (switching) switching.select(model.configId, value);
            else props.onPick(model, value, saveDefault);
          }}
        />,
        modelHost,
      )}
      <SessionComposer key={props.sessionKey} {...props} modelHost={modelHost} onAttachments={setHasAttachments} />
    </>
  );
}

function SessionComposer({
  execution,
  connection,
  draftKey: storageKey,
  initialDraft,
  forceLabel,
  onDisableForce,
  preview,
  harness,
  modelHost,
  onAttachments,
  status,
  locked,
  localCommands,
  commands,
  usage,
  turnStartedAt,
  pickerSignal,
  editing,
  inputRef,
  onSend,
  onSteer,
  onLocal,
  onCancel,
  onPick,
  onSaveEdit,
  onEndEdit,
  searchFiles,
  onError,
}: ComposerProps & {
  modelHost: HTMLDivElement;
  onAttachments: (present: boolean) => void;
}) {
  const { cwd } = harness;
  const draftKey = scoped(storageKey);
  const touch = window.matchMedia("(pointer: coarse)").matches;
  const fileInput = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState(() => readDraft(draftKey) || initialDraft || "");
  const [attachments, setAttachments] = useState<Attachment[]>([]);
  const original = useRef<{ draft: string; attachments: Attachment[]; mentions: string[] } | null>(null);
  const [mentions, setMentions] = useState<string[]>([]);
  const [files, setFiles] = useState<string[]>([]);
  const [index, setIndex] = useState(0);
  const [dismissed, setDismissed] = useState<string | null>(null);
  const [caret, setCaret] = useState(0);
  const [dragging, setDragging] = useState(false);
  const [now, setNow] = useState(Date.now());
  const history = useRef(readHistory(cwd));
  const recall = useRef(-1);
  const activation = useRef(0);
  const parked = useRef<string | null>(null);
  const composerBusy = useRef(false);
  composerBusy.current = !!editing || !!draft || attachments.length > 0;
  const search = useRef(searchFiles);
  search.current = searchFiles;
  const caps = connection.features;
  const accepted = [...(caps.image ? imageTypes : []), ...(caps.audio ? audioTypes : [])];
  const pickers = sessionPickers(connection);
  const switches = pickers.filter((picker) => picker.type === "boolean");
  const working = status === "working";
  const connecting = status === "connecting" || !!execution?.progress;
  const preparation = useRef<{ cancelled: boolean } | null>(null);
  const pickerDisabled = (picker: Picker) =>
    locked || (working && (picker.category ?? picker.configId) !== "mode");
  const known = completionCommands(commands, localCommands);

  const modelSlot = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    modelSlot.current!.append(modelHost);
    return () => modelHost.remove();
  }, [modelHost]);
  useLayoutEffect(() => onAttachments(attachments.length > 0), [attachments.length, onAttachments]);

  // A switch can unmount the composer immediately after the last keystroke.
  useEffect(() => {
    if (!preview && !editing && parked.current === null && !original.current) saveDraft(draftKey, draft);
  }, [draft, editing, draftKey]);

  // Borrow the composer without persisting the proposed edit over the real draft.
  useLayoutEffect(() => {
    if (preview) {
      original.current ??= { draft, attachments, mentions };
      setDraft(preview.filter((block) => block.type === "text").map((block) => block.text).join("\n"));
      setAttachments(restoredAttachments(preview));
      setMentions([]);
    } else if (original.current) {
      setDraft(original.current.draft);
      setAttachments(original.current.attachments);
      setMentions(original.current.mentions);
      original.current = null;
    }
    recall.current = -1;
    const search = modelHost.querySelector<HTMLInputElement>(".picker-search");
    if (search) search.focus({ preventScroll: true });
    else if (!touch || preview) inputRef.current?.focus();
  }, [preview]);

  // Older WebKit lacks `field-sizing`, so the box is grown by hand there.
  useLayoutEffect(() => {
    const node = inputRef.current;
    if (!node || CSS.supports("field-sizing", "content")) return;
    node.style.height = "auto";
    node.style.height = `${Math.min(240, node.scrollHeight)}px`;
  }, [draft]);

  // Editing a queued steer borrows the composer; the draft comes back afterwards.
  useEffect(() => {
    if (editing) {
      parked.current ??= draft;
      setDraft(editing.text);
      inputRef.current?.focus();
    } else if (parked.current !== null) {
      setDraft(parked.current);
      parked.current = null;
    }
    // Only the steer being edited drives this; the draft is read once, to park it.
  }, [editing?.id]);

  // `/name` at the very start, or `@path` ending at the caret.
  const beforeCaret = draft.slice(0, caret);
  const commandQuery = editing ? undefined : /^\/(\S*)$/.exec(draft)?.[1];
  const mention = editing || !caps.fileSearch ? null : /(^|\s)@([^\s@]*)$/.exec(beforeCaret);
  const mentionQuery = mention?.[2];
  const trigger =
    commandQuery !== undefined
      ? `/${commandQuery}`
      : mentionQuery !== undefined
        ? `@${mentionQuery}:${caret}`
        : null;

  useEffect(() => {
    if (mentionQuery === undefined) {
      setFiles([]);
      return;
    }
    let cancelled = false;
    const timer = setTimeout(() => {
      void search.current(mentionQuery, activation.current).then((paths) => {
        if (!cancelled) setFiles(paths.slice(0, 8));
      });
    }, 100);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [mentionQuery]);

  // Each new `@` token is a fresh picker activation, so Kit rescans the workspace.
  const mentioning = mention !== null;
  useEffect(() => {
    if (mentioning) activation.current += 1;
  }, [mentioning]);

  useEffect(() => {
    if (turnStartedAt === undefined) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [turnStartedAt]);

  useEffect(() => {
    // Local paths cannot be dereferenced by a remote harness.
    if (remote || connecting) return;
    let unlisten: (() => void) | undefined;
    let disposed = false;
    try {
      void getCurrentWebview()
        .onDragDropEvent(({ payload }) => {
          if (payload.type === "enter" || payload.type === "over") setDragging(true);
          else setDragging(false);
          if (payload.type === "drop") void addPaths(payload.paths);
        })
        .then((fn) => (disposed ? fn() : (unlisten = fn)))
        .catch(() => {});
    } catch {
      // Not running inside Tauri (for example, a plain browser preview).
    }
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [connecting]);

  const suggestions: Suggestion[] =
    trigger === dismissed
      ? []
      : commandQuery !== undefined
        ? known
            .filter((command) => command.name.startsWith(commandQuery))
            .slice(0, 12)
            .map((command) => ({
              key: command.name,
              label: `/${command.name}`,
              detail: command.description,
              apply: () => {
                setDraft(`/${command.name} `);
                setCaret(command.name.length + 2);
              },
            }))
        : mention
          ? files.map((path) => ({
              key: path,
              label: `@${path}`,
              apply: () => {
                const start = beforeCaret.length - (mentionQuery?.length ?? 0) - 1;
                const next = `${draft.slice(0, start)}@${path} ${draft.slice(caret)}`;
                setDraft(next);
                setCaret(start + path.length + 2);
                setMentions((previous) => (previous.includes(path) ? previous : [...previous, path]));
                requestAnimationFrame(() =>
                  inputRef.current?.setSelectionRange(start + path.length + 2, start + path.length + 2),
                );
              },
            }))
          : [];
  const activeIndex = Math.min(index, Math.max(0, suggestions.length - 1));
  const selectedCommand = known.find((command) => draft === `/${command.name} `);

  function attach(next: Attachment) {
    setAttachments((previous) => {
      if (previous.some((a) => a.key === next.key)) return previous;
      if (previous.length >= maxAttachments) {
        onError(`At most ${maxAttachments} attachments can be pending.`);
        return previous;
      }
      const size = (a: Attachment) => (a.kind === "file" ? 0 : a.size);
      if (previous.reduce((sum, a) => sum + size(a), size(next)) > maxTotalBytes) {
        onError("Attachments can total at most 20 MiB.");
        return previous;
      }
      return [...previous, next];
    });
  }

  async function addPaths(paths: string[]) {
    for (const path of paths) {
      const kind = imagePattern.test(path) && caps.image
        ? "image"
        : audioPattern.test(path) && caps.audio
          ? "audio"
          : "file";
      if (kind === "file") {
        attach({ kind, key: path, name: baseName(path), uri: fileUri(path) });
        continue;
      }
      try {
        const media = await invoke<{ mimeType: string; data: string; size: number }>(
          "acp_read_media",
          { path },
        );
        attach({ kind, key: path, name: baseName(path), uri: fileUri(path), ...media });
      } catch (e) {
        onError(String(e));
      }
    }
  }

  async function choose() {
    if (remote) {
      fileInput.current?.click();
      return;
    }
    try {
      const picked = await open({ multiple: true, directory: false, defaultPath: cwd });
      if (picked) await addPaths(Array.isArray(picked) ? picked : [picked]);
    } catch (e) {
      onError(String(e));
    }
  }

  async function paste(event: React.ClipboardEvent) {
    const images = [...event.clipboardData.files].filter((file) => file.type.startsWith("image/"));
    if (!images.length || editing) return;
    event.preventDefault();
    if (!caps.image) {
      onError("This agent does not accept image attachments.");
      return;
    }
    await addMedia(images);
  }

  async function addMedia(files: File[]) {
    if (files.length + attachments.length > maxAttachments) {
      onError(`At most ${maxAttachments} attachments can be pending.`);
      return;
    }
    for (const file of files) {
      if (!accepted.includes(file.type)) {
        onError(`Unsupported attachment: ${file.name}. Choose ${accepted.join(", ")}.`);
        continue;
      }
      if (file.size > 10 * 1024 * 1024) {
        onError("Files larger than 10 MiB cannot be attached.");
        continue;
      }
      try {
        const mimeType = file.type === "audio/x-wav" ? "audio/wav"
          : file.type === "audio/mp3" ? "audio/mpeg" : file.type;
        attach({
          kind: imageTypes.includes(file.type) ? "image" : "audio",
          key: `media:${Date.now()}:${file.name}`,
          name: file.name || "Pasted image",
          mimeType,
          data: await readBlob(file),
          size: file.size,
        });
      } catch (error) {
        onError(String(error));
      }
    }
  }

  function blocks(): PromptBlock[] {
    const out: PromptBlock[] = [];
    if (draft.trim()) out.push({ type: "text", text: draft });
    for (const path of mentions)
      if (draft.includes(`@${path}`) && cwd)
        out.push({
          type: "resource_link",
          uri: fileUri(`${cwd.replace(/\/$/, "")}/${path}`),
          name: path,
        });
    for (const attachment of attachments) {
      if (attachment.kind === "file")
        out.push({ type: "resource_link", uri: attachment.uri, name: attachment.name });
      else if (attachment.kind === "image")
        out.push({
          type: "image",
          mimeType: attachment.mimeType,
          data: attachment.data,
          ...(attachment.uri ? { uri: attachment.uri } : {}),
        });
      else out.push({ type: "audio", mimeType: attachment.mimeType, data: attachment.data });
    }
    return out;
  }

  function clear() {
    if (draft.trim()) {
      history.current = [draft, ...history.current.filter((h) => h !== draft)].slice(0, historyLimit);
      try {
        localStorage.setItem(historyKey(cwd), JSON.stringify(history.current));
      } catch {
        // History is a convenience; it still works in memory for this session.
      }
    }
    recall.current = -1;
    composerBusy.current = false;
    saveDraft(draftKey, "");
    setDraft("");
    setCaret(0);
    setAttachments([]);
    setMentions([]);
  }

  function submit(event?: FormEvent) {
    event?.preventDefault();
    if (preparation.current || execution?.progress) return;
    if (editing) {
      const text = draft.trim();
      if (!text) return;
      void onSaveEdit(editing.id, text)
        .then(onEndEdit)
        .catch((e) => onError(String(e)));
      return;
    }
    const text = draft.trim();
    if (!text && !attachments.length) return;
    if (preview) {
      if (status === "ready" && !locked) onSend(blocks());
      return;
    }
    const token = /^\/(\S+)/.exec(text)?.[1];
    if (working) {
      if (token === "usage" && caps.providerCommands && onLocal(text)) {
        clear();
        return;
      }
      if (token && known.some((command) => command.name === token)) {
        onError(`/${token} is available when the session is idle.`);
        return;
      }
      const sending = blocks();
      // Consume this draft before another Enter can submit it. Acknowledgement
      // can arrive after the user has already started typing the next message.
      clear();
      void onSteer(sending).catch((e) => {
        // Never mix a rejected message's attachments into another draft.
        if (!composerBusy.current) {
          composerBusy.current = true;
          setDraft(draft);
          setAttachments(attachments);
          setMentions(mentions);
        }
        onError(String(e));
      });
      return;
    }
    if (status !== "ready" || locked) return;
    if (!attachments.length && localCommands.some((c) => c.name === token) && onLocal(text)) {
      clear();
      return;
    }
    const sending = blocks();
    if (execution && execution.host !== machine) {
      // Keep the source draft persisted while a destination is being prepared.
      // The view may unmount as soon as the new machine takes over.
      const attempt = { cancelled: false };
      preparation.current = attempt;
      void (async () => {
        try {
          const result = await onSend(sending);
          if (!attempt.cancelled && result !== "session-lost") clear();
        } catch (error) {
          if (!attempt.cancelled) onError(String(error));
        } finally {
          preparation.current = null;
        }
      })();
      return;
    }
    clear();
    void onSend(sending)?.then(result => {
      if (result !== "session-lost" || composerBusy.current) return;
      composerBusy.current = true;
      setDraft(draft);
      setAttachments(attachments);
      setMentions(mentions);
    }).catch(error => onError(String(error)));
  }

  function deleteBack(pattern: RegExp, target: HTMLTextAreaElement) {
    const start = target.selectionStart;
    const before = draft.slice(0, start).replace(pattern, "");
    setDraft(before + draft.slice(target.selectionEnd));
    requestAnimationFrame(() => target.setSelectionRange(before.length, before.length));
  }

  function onKeyDown(event: React.KeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing) return;
    if (touch && event.key === "Enter" && !event.metaKey && !event.ctrlKey) return;
    if (suggestions.length) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        const step = event.key === "ArrowDown" ? 1 : -1;
        setIndex((activeIndex + step + suggestions.length) % suggestions.length);
        return;
      }
      if (event.key === "Tab" || (event.key === "Enter" && !event.shiftKey && !event.altKey)) {
        event.preventDefault();
        suggestions[activeIndex].apply();
        setIndex(0);
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        setDismissed(trigger);
        return;
      }
    }
    if (event.key === "Enter" && !event.shiftKey && !event.altKey) {
      event.preventDefault();
      if (!event.repeat) submit();
      return;
    }
    if (event.key === "Escape") {
      if (editing) {
        event.preventDefault();
        event.stopPropagation();
        onEndEdit();
      } else if (working) {
        event.preventDefault();
        onCancel();
      }
      return;
    }
    if (event.ctrlKey && !event.metaKey) {
      const target = event.currentTarget;
      if (event.key === "c" && target.selectionStart === target.selectionEnd) {
        event.preventDefault();
        if (working) onCancel();
        else if (!editing && !preview) clear();
        return;
      }
      if (event.key === "w") {
        event.preventDefault();
        deleteBack(/\S*\s*$/, target);
        return;
      }
      if (event.key === "u") {
        event.preventDefault();
        deleteBack(/[^\n]*$/, target);
        return;
      }
    }
    const atStart = event.currentTarget.selectionStart === 0 && event.currentTarget.selectionEnd === 0;
    if (
      event.key === "ArrowUp" &&
      !editing &&
      history.current.length &&
      (!draft || (recall.current >= 0 && atStart))
    ) {
      event.preventDefault();
      recall.current = Math.min(history.current.length - 1, recall.current + 1);
      setDraft(history.current[recall.current]);
    } else if (event.key === "ArrowDown" && !editing && recall.current >= 0 && atStart) {
      event.preventDefault();
      recall.current -= 1;
      setDraft(recall.current >= 0 ? history.current[recall.current] : "");
    }
  }

  const bar = useRef<HTMLDivElement>(null);
  const settings = useRef<HTMLDialogElement>(null);
  const [compact, setCompact] = useState(false);
  useLayoutEffect(() => {
    const element = bar.current!;
    const measure = () => setCompact(element.clientWidth <= 740);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const selects = pickers.filter((picker) => picker.type === "select");
  useLayoutEffect(() => {
    if (pickerSignal && pickerSignal.category !== "model" &&
        selects.some((picker) => picker.category === pickerSignal.category)) {
      settings.current?.showModal();
    }
  }, [pickerSignal]);

  const renderPicker = (picker: Picker) => (
    <ConfigPicker
      key={picker.configId}
      picker={picker}
      disabled={pickerDisabled(picker)}
      openSignal={pickerSignal?.category === picker.category ? pickerSignal?.nonce : undefined}
      canSaveDefault={caps.saveDefaults}
      onSelect={(value, saveDefault) => onPick(picker, value, saveDefault)}
    />
  );
  const options = (
    <>
      {selects.filter((picker) => !isModel(picker)).map(renderPicker)}
      {switches.length ? (
        <HarnessSwitches
          stacked={compact}
          pickers={switches}
          disabled={pickerDisabled}
          onToggle={(picker) => onPick(picker, !picker.currentValue, false)}
        />
      ) : !compact && <span className="spacer" />}
      {pickers.length > 0 && (
        <SaveProfile labeled={compact} harness={harness} connection={connection} disabled={locked} />
      )}
    </>
  );

  const hasInput = !!draft.trim() || attachments.length > 0;
  const canSend = !connecting && !locked && (editing ? !!draft.trim() : hasInput && (status === "ready" || working));
  return (
    <form
      className={dragging ? "composer dragging" : "composer"}
      onSubmit={submit}
      aria-busy={connecting}
    >
      <div
        className={editing || preview ? "composer-card editing" : working ? "composer-card steering" : "composer-card"}
        onClick={(event) => {
          if (event.target === event.currentTarget) inputRef.current?.focus();
        }}
      >
        {suggestions.length > 0 && (
          <ul
            inert={connecting}
            className="suggestions"
            role="listbox"
            aria-label={commandQuery !== undefined ? "Commands" : "Files"}
          >
            {suggestions.map((suggestion, i) => (
              <li key={suggestion.key}>
                <button
                  type="button"
                  role="option"
                  aria-selected={i === activeIndex}
                  className={i === activeIndex ? "active" : undefined}
                  onMouseEnter={() => setIndex(i)}
                  onMouseDown={(event) => event.preventDefault()}
                  onClick={() => {
                    suggestion.apply();
                    setIndex(0);
                    inputRef.current?.focus();
                  }}
                >
                  <span>{suggestion.label}</span>
                  {suggestion.detail && <small>{suggestion.detail}</small>}
                </button>
              </li>
            ))}
            {!touch && (
              <li className="suggestions-hint" aria-hidden>
                ↑↓ to move · ↵ or tab to insert · esc to close
              </li>
            )}
          </ul>
        )}
        {attachments.length > 0 && (
          <ul inert={connecting} className="attachments" aria-label="Attachments">
            {attachments.map((attachment) => (
              <li
                key={attachment.key}
                title={attachment.kind === "file" ? attachment.uri : attachment.name}
              >
                {attachment.kind === "image" ? (
                  <img src={`data:${attachment.mimeType};base64,${attachment.data}`} alt="" />
                ) : (
                  <span className="kind">{attachment.kind}</span>
                )}
                <span>{attachment.name}</span>
                <button
                  type="button"
                  aria-label={`Remove ${attachment.name}`}
                  onClick={() =>
                    setAttachments((previous) => previous.filter((a) => a.key !== attachment.key))
                  }
                >
                  ×
                </button>
              </li>
            ))}
          </ul>
        )}
        <textarea
          ref={inputRef}
          aria-label="Prompt"
          enterKeyHint={touch ? "enter" : "send"}
          autoCapitalize="none"
          autoCorrect="off"
          value={draft}
          disabled={connecting || (!!preview && locked)}
          onChange={(event) => {
            setDraft(event.target.value);
            setCaret(event.target.selectionStart);
            setDismissed(null);
            setIndex(0);
            recall.current = -1;
          }}
          onSelect={(event) => setCaret(event.currentTarget.selectionStart)}
          onKeyDown={onKeyDown}
          onPaste={(event) => void paste(event)}
          placeholder={
            touch ? (editing ? "Edit queued message" : working ? "Steer this turn" : "Ask anything")
              : editing ? "Edit the queued message — ↵ to save, esc to cancel"
              : selectedCommand?.input?.hint ??
                (working
                  ? caps.steer
                    ? "Steer this turn — ↵ to send, esc to stop"
                    : "Steer after the current action — ↵ to send, esc to stop"
                  : `Ask ${connection.info?.title || connection.info?.name || "anything"} — / for commands${caps.fileSearch ? ", @ for files" : ""}`)
          }
          rows={1}
        />
      {execution?.progress && (
        <div className="composer-preparation">
          <span role="status">{execution.progress}</span>
          <button type="button" onClick={() => {
            if (preparation.current) preparation.current.cancelled = true;
            execution.cancel();
          }}>Cancel</button>
        </div>
      )}
      <div ref={bar} className={compact ? "composer-bar compact" : "composer-bar"}>
        {remote && (
          <input
            ref={fileInput}
            type="file"
            hidden
            multiple
            accept={accepted.join(",")}
            onChange={(event) => {
              const files = Array.from(event.currentTarget.files ?? []);
              event.currentTarget.value = "";
              void addMedia(files);
            }}
          />
        )}
        {editing ? (
          <button type="button" className="icon" aria-label="Cancel edit" onClick={onEndEdit}>
            <Icon name="x" />
          </button>
        ) : (!remote || accepted.length > 0) && (
          <button
            type="button"
            className="icon"
            title={remote ? "Attach media" : "Attach files (or paste / drop them)"}
            disabled={connecting}
            aria-label="Attach files"
            onClick={() => void choose()}
          >
            <Icon name="plus" />
          </button>
        )}
        <div className="model-slot" ref={modelSlot} />
        {execution && <ExecutionPicker execution={execution} disabled={connecting || locked || working} />}
        <div className="contents" inert={connecting}>
          {compact && pickers.length > 0 ? (
            <>
              <button type="button" className="icon" aria-label="Configuration" aria-haspopup="dialog"
                onClick={() => settings.current?.showModal()}>
                <Icon name="sliders" />
              </button>
              <dialog ref={settings} className="composer-settings" aria-label="Configuration"
                onClick={(event) => {
                  if (event.target === event.currentTarget) settings.current?.close();
                }}
                onKeyDown={(event) => event.stopPropagation()}>
                <div>
                  <header>
                    Configuration
                    <button type="button" className="icon" aria-label="Close configuration"
                      onClick={() => settings.current?.close()}>
                      <Icon name="x" />
                    </button>
                  </header>
                  {options}
                </div>
              </dialog>
            </>
          ) : options}
          {forceLabel && <ForceApproval label={forceLabel} onDisable={onDisableForce} />}
        </div>
        {turnStartedAt !== undefined && (
          <span className="elapsed" title="Time since your last prompt">
            {elapsed(Math.max(0, now - turnStartedAt))}
          </span>
        )}
        <UsageMeter usage={usage} />
        {working && !(compact && hasInput) && (
          <button
            type="button"
            className="send stop"
            title="Cancel turn (esc)"
            aria-label="Cancel turn"
            onClick={onCancel}
          >
            <Icon name="stop" />
          </button>
        )}
        {(!working || hasInput) && (
          <button
            className="send"
            title={editing ? "Save edit" : preview ? "Send as a new branch (↵)" : working ? "Steer this turn (↵)" : "Send (↵)"}
            aria-label={editing ? "Save edit" : working ? "Steer" : "Send"}
            disabled={!canSend}
          >
            {connecting ? <span className="spin" /> : <Icon name={editing ? "check" : "up"} />}
          </button>
        )}
      </div>
      </div>
    </form>
  );
}
