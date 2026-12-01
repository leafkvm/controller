import { useCallback, useEffect } from "react";

import { MacroPhase, type MacroEvent } from "@/api/gen/input_pb";
import { keyboardTracker } from "@/hooks/keyboardTracker";
import { useKeyTapperStore, type KeyTapperState } from "@/hooks/stores";
import {
  request,
  requestValue,
  getSession,
  useKvmAccess,
  useKvmConnection,
  type RequestArmInit,
} from "@/hooks/useKvmClient";
import { useKvmEvent } from "@/hooks/useProperty";
import { keys } from "@/keyboardMappings";
import notifications from "@/notifications";

// Events can arrive before the response that gives us our execution ID.
const earlyEvents = new Map<string, MacroEvent>();
let ownerSession: ReturnType<typeof getSession> = null;

export function keyTapperScript(
  state: Pick<KeyTapperState, "key1" | "key2" | "key3" | "intervalMs" | "autoStopSec">,
): string {
  const usages = [state.key1, state.key2, state.key3]
    .filter(slot => slot && slot !== "None")
    .map(slot => {
      const usage = (keys as Record<string, number>)[slot];
      if (usage === undefined) throw new Error(`Unknown key: ${slot}`);
      return usage;
    });
  if (!usages.length) throw new Error("Select at least one key.");
  const { intervalMs, autoStopSec } = state;
  if (!Number.isInteger(intervalMs) || intervalMs < 100 || intervalMs > 5000) {
    throw new Error("Interval must be between 100 and 5000 ms.");
  }
  if (!Number.isInteger(autoStopSec) || autoStopSec < 5 || autoStopSec > 600) {
    throw new Error("Auto-stop must be between 5 and 600 seconds.");
  }
  const duration = autoStopSec * 1000;
  const fullIntervals = Math.floor(duration / intervalMs);
  const remainder = duration % intervalMs;
  const tap = `keyboard::tap([${usages.join(",")}]);`;
  // A tap holds for 20 ms. The rest of each interval is spent released.
  const lines = [
    "keyboard::set_tap_speed(20, 0);",
    `for i in 0..${fullIntervals} {`,
    `    ${tap}`,
    `    wait_ms(${intervalMs - 20});`,
    "}",
  ];
  if (remainder >= 20) {
    lines.push(tap, `wait_ms(${remainder - 20});`);
  } else if (remainder > 0) {
    // Shorten the last hold so the macro ends at the requested duration.
    lines.push(`keyboard::set_tap_speed(${remainder}, 0);`, tap);
  }
  return lines.join("\n");
}

function applyTapperEvent(event: MacroEvent) {
  const state = useKeyTapperStore.getState();
  if (!state.isActive || state.executionId !== event.executionId) return;
  switch (event.phase) {
    case MacroPhase.PAUSED:
      state.setPaused(true);
      break;
    case MacroPhase.RESUMED:
      state.setPaused(false);
      break;
    case MacroPhase.FINISHED:
    case MacroPhase.CANCELLED:
    case MacroPhase.FAILED:
      state.setActive(false);
      break;
  }
}

// Mounted with the connection provider so popovers never own run tracking.
// All timing and auto-stop now live in the single server-side Rhai run.
export function useKeyTapperEngine() {
  const session = useKvmConnection(state => state.client?.session ?? null);
  useEffect(() => {
    // Never send controls for the old device/run through a new session.
    if (ownerSession && ownerSession !== session) {
      ownerSession = null;
      earlyEvents.clear();
      useKeyTapperStore.getState().setActive(false);
    }
  }, [session]);
  useKvmEvent("macroEvent", event => {
    const state = useKeyTapperStore.getState();
    if (!state.isActive) return;
    if (!state.executionId) earlyEvents.set(event.executionId, event);
    else applyTapperEvent(event);
  });
}

export function useKeyTapperControls() {
  const isActive = useKeyTapperStore(s => s.isActive);
  const isPaused = useKeyTapperStore(s => s.isPaused);
  const isPending = useKeyTapperStore(s => s.isPending);
  const key1 = useKeyTapperStore(s => s.key1);
  const key2 = useKeyTapperStore(s => s.key2);
  const key3 = useKeyTapperStore(s => s.key3);
  const { canControl } = useKvmAccess();
  const isConnected = useKvmConnection(s => s.status === "connected");
  const canControlRun = canControl && isConnected && !isPending;
  const canStart = canControlRun && [key1, key2, key3].some(slot => slot in keys);

  const start = useCallback(async () => {
    if (!canStart || useKeyTapperStore.getState().isActive) return;
    let script: string;
    try {
      script = keyTapperScript(useKeyTapperStore.getState());
    } catch (error) {
      notifications.error(error instanceof Error ? error.message : String(error));
      return;
    }
    earlyEvents.clear();
    const session = getSession();
    if (!session) return;
    ownerSession = session;
    useKeyTapperStore.getState().setActive(true);
    useKeyTapperStore.setState({ isPending: true });
    keyboardTracker.releaseAll();
    const result = await requestValue(
      {
        case: "runMacro",
        value: { source: { case: "script", value: new TextEncoder().encode(script) } },
      },
      "runMacro",
      { activity: { kind: "keyTapper" } },
    );
    if (ownerSession !== session || getSession() !== session) return;
    if (!result.ok || !result.value.executionId || result.value.error) {
      useKeyTapperStore.getState().setActive(false);
      if (result.ok) notifications.error(result.value.error || "Could not start Key Tapper.");
      earlyEvents.clear();
      return;
    }
    useKeyTapperStore.setState({ executionId: result.value.executionId, isPending: false });
    const early = earlyEvents.get(result.value.executionId);
    earlyEvents.clear();
    if (early) applyTapperEvent(early);
  }, [canStart]);

  const control = useCallback(
    async (
      action: Extract<
        RequestArmInit,
        {
          case: "pauseMacro" | "resumeMacro" | "cancelMacro";
        }
      >,
    ) => {
      const state = useKeyTapperStore.getState();
      if (
        !canControlRun ||
        !state.isActive ||
        !state.executionId ||
        state.isPending ||
        ownerSession !== getSession()
      )
        return;
      useKeyTapperStore.setState({ isPending: true });
      await request(action);
      if (useKeyTapperStore.getState().executionId === state.executionId) {
        useKeyTapperStore.setState({ isPending: false });
      }
    },
    [canControlRun],
  );

  return {
    isActive,
    isPaused,
    isPending,
    canStart,
    canControlRun,
    start,
    stop: () => control({ case: "cancelMacro", value: {} }),
    pause: () => control({ case: "pauseMacro", value: {} }),
    resume: () => control({ case: "resumeMacro", value: {} }),
  };
}
