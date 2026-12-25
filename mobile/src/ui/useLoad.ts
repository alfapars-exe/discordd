import { useCallback, useEffect, useRef, useState } from 'react';
import type { APIResponse } from '../../../client/src/types';

type State<T> = { data?: T; loading: boolean; failed: boolean };

/**
 * Asks when the page opens and again on `reload()`; only the latest answer counts
 * and the last good one stays visible. `load` must be the same function between
 * renders, a new one asks anew.
 */
export function useLoad<T>(load: () => Promise<APIResponse<T>>) {
  const [state, setState] = useState<State<T>>({ loading: true, failed: false });
  const latest = useRef(0);

  const reload = useCallback(async () => {
    const mine = ++latest.current;
    setState((now) => ({ ...now, loading: true, failed: false }));
    const answer = await load().catch(() => undefined);
    if (mine !== latest.current) return;
    if (answer?.success) setState({ data: answer.data, loading: false, failed: false });
    else setState((now) => ({ ...now, loading: false, failed: true }));
  }, [load]);

  useEffect(() => {
    const asked = latest;
    void reload();
    return () => {
      asked.current++;
    };
  }, [reload]);

  /** Changes what is shown without asking again. */
  const change = useCallback(
    (next: (data: T) => T) =>
      setState((now) => (now.data === undefined ? now : { ...now, data: next(now.data) })),
    [],
  );
  return { ...state, reload, change };
}
