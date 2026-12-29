// Fetches when its key changes, and again on `reload` or `poll`. Our own
// code, so that the pages need no data-fetching library (design D6).
//
// A page never stops being up to date without saying so. One fetch runs at a
// time and is let finish, so that an answer slower than the page asks for
// still arrives. The last answer stays when a later one fails, and `late`
// says since when.
import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "./client";

export interface Late {
  /** When the answer shown arrived; nothing before the first one. */
  since?: number;
  /** What went wrong; nothing when there is no answer at all. */
  error?: Error;
}

export interface Fetched<T> {
  data: T | undefined;
  error: Error | undefined;
  /** Set while the page gets no answer, or none newer than the one it shows. */
  late: Late | undefined;
  /** Fetches again, after a fetch already on its way. */
  reload: () => void;
  /** Fetches again, unless a fetch is already on its way. */
  poll: () => void;
}

/** An answer that takes longer than this is late. */
const LATE_MS = 10_000;
/** After this long, asks again instead. */
const GIVE_UP_MS = 30_000;
/** The first answer may take longer, such as a long list of files. */
const GIVE_UP_FIRST_MS = 60_000;
/** The pause before asking again after a failure. */
const RETRY_MS = 3_000;

const asError = (e: unknown) => (e instanceof Error ? e : new Error(String(e)));

/** The server's own answer that asking again would not change. */
const isFinal = (e: Error) => e instanceof ApiError && e.status < 500;

/** The server, or its database, is away: it may be back in a moment. */
export const isAway = (e: Error) => !(e instanceof ApiError) || [502, 503, 504].includes(e.status);

export function useFetch<T>(key: string, load: (signal: AbortSignal) => Promise<T>): Fetched<T> {
  // Each answer is kept with the key it was fetched for, so a page never
  // shows another address's answer while its own is on its way.
  const [got, setGot] = useState<{ key: string; data?: T; error?: Error; late?: Late }>({ key: "" });
  const loadRef = useRef(load);
  loadRef.current = load;
  const ask = useRef<(queue: boolean) => void>(() => {});
  useEffect(() => {
    let over = false;
    let again = false;
    let current: AbortController | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    /** When the last good answer arrived. */
    let since: number | undefined;
    const isLate = (error?: Error) => {
      setGot((g) => ({ ...(g.key === key ? g : { key }), late: { since, error } }));
    };
    const run = async () => {
      if (retry) clearTimeout(retry);
      retry = undefined;
      const ac = new AbortController();
      current = ac;
      const patience = since === undefined ? GIVE_UP_FIRST_MS : GIVE_UP_MS;
      const timers = [setTimeout(() => isLate(), LATE_MS), setTimeout(() => ac.abort(), patience)];
      let failed: Error | undefined;
      try {
        const data = await loadRef.current(ac.signal);
        if (over) return;
        since = Date.now();
        setGot({ key, data });
      } catch (e) {
        if (over) return;
        failed = asError(e);
        if (ac.signal.aborted) {
          isLate();
        } else if (since === undefined || isFinal(failed)) {
          since = undefined;
          setGot({ key, error: failed });
        } else {
          isLate(failed);
        }
      } finally {
        timers.forEach(clearTimeout);
        current = undefined;
      }
      if (again) {
        again = false;
        void run();
      } else if (failed && (ac.signal.aborted || (!isFinal(failed) && (since !== undefined || isAway(failed))))) {
        retry = setTimeout(() => void run(), RETRY_MS);
      }
    };
    ask.current = (queue) => {
      if (!current) void run();
      else if (queue) again = true;
    };
    void run();
    return () => {
      over = true;
      ask.current = () => {};
      if (retry) clearTimeout(retry);
      current?.abort();
    };
  }, [key]);
  const reload = useCallback(() => ask.current(true), []);
  const poll = useCallback(() => ask.current(false), []);
  const mine = got.key === key;
  return {
    data: mine ? got.data : undefined,
    error: mine ? got.error : undefined,
    late: mine ? got.late : undefined,
    reload,
    poll,
  };
}

/** Calls `fn` every `ms` while `active`. */
export function useInterval(fn: () => void, ms: number, active: boolean) {
  const ref = useRef(fn);
  ref.current = fn;
  useEffect(() => {
    if (!active) return;
    const id = setInterval(() => ref.current(), ms);
    return () => clearInterval(id);
  }, [ms, active]);
}
