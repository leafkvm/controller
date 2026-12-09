// Keyboard output for the protobuf input plane.
//
// What changed from the JSON-RPC/HID-RPC era:
//   * Presses go through one page-wide `KeyboardTracker` that owns the
//     held set and sends WHOLE-STATE `InputReport.keyboard` frames, plus
//     the 100 ms keepalive the server requires (see keyboardTracker.ts).
//     There is no per-key arm and no client-side rollover simulation —
//     the authoritative held set is `Property.keys_down_state`, pushed by
//     the server, and the LED state is `Property.keyboard_led_state`.
//   * Macros and paste run SERVER-side via `Request.run_macro`,
//     so playback survives navigation and every client sees the progress
//     (`Event.macro_event`). The old client-side step loop, its
//     AbortController and the promise-per-keystroke pattern are gone —
//     input is fire-and-forget and cannot be awaited.
//   * The legacy-firmware fallback (`hidRpcDisabled`, the -32601 probe) is
//     deleted outright; the new protocol has no version handshake.
//
// `MacroStep` remains for virtual keyboard shortcuts. Stored macros are
// Rhai files and run by path through `executeStoredMacro`.

import { useCallback } from "react";

import { keyboardTracker } from "@/hooks/keyboardTracker";
import { useSettingsStore, useUiStore } from "@/hooks/stores";
import { canSendInput, request } from "@/hooks/useKvmClient";
import { keys as keyCodes } from "@/keyboardMappings";
import type { KeyboardLayoutTable } from "@/api/index";
import { pasteScript } from "@/lib/pasteScript";

export interface MacroStep {
  keys: string[] | null;
  modifiers: string[] | null;
  delay: number;
}

export type MacroSteps = MacroStep[];

export default function useKeyboard() {
  /** On-screen and explicit target keys bypass physical keyboard remapping. */
  const handleKeyPress = useCallback((key: number, press: boolean) => {
    // Releases still pass, so nothing held can get stuck.
    if (press && !useSettingsStore.getState().controlMode) {
      useUiStore.getState().flashControlButton();
      return;
    }
    if (canSendInput()) keyboardTracker.pressTarget(key, press);
  }, []);

  /** Browser keyboard events retain their native modifier identity. */
  const handlePhysicalKeyPress = useCallback((key: number, press: boolean) => {
    if (press && !useSettingsStore.getState().controlMode) {
      useUiStore.getState().flashControlButton();
      return;
    }
    if (canSendInput()) keyboardTracker.press(key, press);
  }, []);

  /**
   * Release modifiers an event reports as up. Call from every key and
   * pointer handler: it is the only way to notice keyups swallowed by a
   * system shortcut that does not blur the window (see KeyboardTracker).
   */
  const syncModifiers = useCallback((e: KeyboardEvent | MouseEvent) => {
    keyboardTracker.syncModifiers(e);
  }, []);

  /** Release everything. Used on blur, on tab hide, and around macros. */
  const resetKeyboardState = useCallback(async () => {
    keyboardTracker.releaseAll();
  }, []);

  /**
   * Play transient virtual keyboard shortcuts on the device.
   */
  const executeMacro = useCallback(async (steps: MacroSteps, isPaste = false) => {
    if (!canSendInput()) return;
    // Paste is its own explicit action; the rest are virtual keyboard keys.
    if (!isPaste && !useSettingsStore.getState().controlMode) {
      useUiStore.getState().flashControlButton();
      return;
    }
    // A macro drives the same guest keyboard: anything this client is
    // holding would be mixed into the playback.
    keyboardTracker.releaseAll();

    const lines = ["keyboard::set_tap_speed(20, 20);"];
    for (const step of steps) {
      const usages = [...(step.modifiers ?? []), ...(step.keys ?? [])]
        .map(name => (keyCodes as Record<string, number>)[name])
        .filter((usage): usage is number => usage !== undefined);
      if (usages.length) lines.push(`keyboard::tap([${usages.join(",")}]);`);
      lines.push(`wait_ms(${step.delay || 100});`);
    }
    await request(
      {
        case: "runMacro",
        value: {
          source: {
            case: "script",
            value: new TextEncoder().encode(lines.join("\n")),
          },
          paste: isPaste,
        },
      },
      { activity: { kind: isPaste ? "paste" : "macro" } },
    );
  }, []);

  const executeStoredMacro = useCallback(async (path: string) => {
    if (!canSendInput()) return;
    keyboardTracker.releaseAll();
    await request({
      case: "runMacro",
      value: { source: { case: "path", value: path }, paste: false },
    });
  }, []);

  const executePaste = useCallback(
    async (text: string, layoutId: string, table: KeyboardLayoutTable | null, delay: number) => {
      if (!canSendInput()) return;
      const script = pasteScript(text, layoutId, table, delay);
      if (!script) return;
      keyboardTracker.releaseAll();
      await request(
        {
          case: "runMacro",
          value: {
            source: { case: "script", value: new TextEncoder().encode(script) },
            paste: true,
          },
        },
        { activity: { kind: "paste" } },
      );
    },
    [],
  );

  const cancelExecuteMacro = useCallback(async () => {
    if (!canSendInput()) return;
    await request({ case: "cancelMacro", value: {} });
  }, []);

  const cleanup = useCallback(() => {
    keyboardTracker.releaseAll();
  }, []);

  const pauseExecuteMacro = useCallback(async () => {
    if (!canSendInput()) return;
    await request({ case: "pauseMacro", value: {} });
  }, []);

  const resumeExecuteMacro = useCallback(async () => {
    if (!canSendInput()) return;
    await request({ case: "resumeMacro", value: {} });
  }, []);

  return {
    handleKeyPress,
    handlePhysicalKeyPress,
    syncModifiers,
    resetKeyboardState,
    executeMacro,
    executePaste,
    executeStoredMacro,
    cleanup,
    cancelExecuteMacro,
    pauseExecuteMacro,
    resumeExecuteMacro,
  };
}
