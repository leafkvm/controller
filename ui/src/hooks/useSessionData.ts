// Data read from the device on request — a file listing, a file, a bulk
// answer such as the timezone list — as React state that follows the
// connection. (Pushed properties need none of this: see useProperty.)
//
//   const { data, error, reload } = useSessionData(
//     "media",
//     session => listFiles(session, "media"),
//     { refreshOn: "filesChanged" },
//   );
//
// `load` runs once a session is up, and again on every reconnect, whenever
// `key` changes, on each `refreshOn` event and on `reload()`. A null `key`
// loads nothing. An answer overtaken by a newer load is dropped. While a
// reload is in flight the previous data stays; after a `key` change,
// `data` is undefined until that key's first answer.
//
// Never call `getSession()` in a component to fetch: a page opened by URL
// renders before the session exists, and nothing would fetch again.
import { useCallback, useEffect, useEffectEvent, useState } from "react";

import type { RpcSession } from "@/api/session";
import { getSession, useSessionGeneration } from "@/hooks/useKvmClient";
import { type EventCase, useKvmEvent } from "@/hooks/useProperty";

export interface SessionData<T> {
  /** The current key's last successful load; undefined until one finished. */
  data: T | undefined;
  /** Why the last load failed; cleared by the next success. */
  error: string | null;
  reload: () => void;
}

export function useSessionData<T>(
  key: string | null,
  load: (session: RpcSession) => Promise<T>,
  options: {
    /** An event that means the data changed on the device. */
    refreshOn?: EventCase;
    /** Called on each failed load, e.g. to show a notification. */
    onError?: (error: string) => void;
  } = {},
): SessionData<T> {
  const generation = useSessionGeneration();
  const [nonce, setNonce] = useState(0);
  const [result, setResult] = useState<{ key: string; data: T } | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = useEffectEvent((session: RpcSession) => load(session));
  const failed = useEffectEvent((message: string) => options.onError?.(message));

  useEffect(() => {
    if (key === null || generation === 0) return;
    const session = getSession();
    if (!session) return;
    let current = true;
    run(session).then(
      data => {
        if (!current) return;
        setResult({ key, data });
        setError(null);
      },
      (e: unknown) => {
        if (!current) return;
        const message = e instanceof Error ? e.message : String(e);
        setError(message);
        failed(message);
      },
    );
    return () => {
      current = false;
    };
  }, [key, generation, nonce]);

  const reload = useCallback(() => setNonce(n => n + 1), []);
  useKvmEvent(options.refreshOn ?? null, reload);

  return { data: result !== null && result.key === key ? result.data : undefined, error, reload };
}
