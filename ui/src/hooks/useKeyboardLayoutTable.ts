import { useEffect, useState } from "react";

import { keyboardLayoutTable, type KeyboardLayoutTable } from "@/api/index";
import { useKvmClientContext } from "@/providers/KvmClientContext";

// One request per device and layout while the page lives: the tables are
// built into the firmware. A failed request is retried on the next use.
const tables = new Map<string, Promise<KeyboardLayoutTable>>();

/** The device's typing table for layout `id` (what keyboard::type can
 * type): `undefined` while it loads, `null` if the request failed. */
export default function useKeyboardLayoutTable(id: string): KeyboardLayoutTable | null | undefined {
  const { baseUrl, token } = useKvmClientContext();
  const key = `${baseUrl}\n${id}`;
  const [loaded, setLoaded] = useState<{ key: string; table: KeyboardLayoutTable | null }>();

  useEffect(() => {
    if (!token) return;
    let current = true;
    let request = tables.get(key);
    if (!request) {
      request = keyboardLayoutTable(baseUrl, token, id);
      tables.set(key, request);
      request.catch(() => tables.delete(key));
    }
    request.then(
      table => current && setLoaded({ key, table }),
      () => current && setLoaded({ key, table: null }),
    );
    return () => {
      current = false;
    };
  }, [baseUrl, token, id, key]);

  return loaded?.key === key ? loaded.table : undefined;
}
