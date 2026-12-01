import { listMacros, type MacroEntry } from "@/lib/macros";

import { reportFailure } from "./useKvmClient";
import { useSessionData } from "./useSessionData";

export function useMacros(): {
  macros: MacroEntry[];
  loaded: boolean;
  reload: () => void;
} {
  const { data, reload } = useSessionData("macros", listMacros, {
    refreshOn: "filesChanged",
    onError: reportFailure,
  });
  return { macros: data ?? [], loaded: data !== undefined, reload };
}
