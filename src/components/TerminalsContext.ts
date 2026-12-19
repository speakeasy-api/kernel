import { createContext } from "react";
import type { Terminal } from "../lib/acp";

/** Agent-owned terminals of the session being rendered, for `terminal` tool content. */
export const TerminalsContext = createContext<Record<string, Terminal>>({});
