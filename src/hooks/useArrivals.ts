import { useRef } from "react";

/**
 * First-seen times for timeline entries. ACP updates carry no timestamps, so
 * entries are stamped when the client first renders them; replayed history
 * from session/load shares the load time.
 */
export function useArrivals(scope: string | undefined) {
  const state = useRef({ scope, times: new Map<string, Date>() });
  if (state.current.scope !== scope)
    state.current = { scope, times: new Map() };
  return (key: string) => {
    const { times } = state.current;
    let time = times.get(key);
    if (!time) {
      time = new Date();
      times.set(key, time);
    }
    return time;
  };
}
