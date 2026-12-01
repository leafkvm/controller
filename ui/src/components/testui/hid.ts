// Browser KeyboardEvent.code -> USB HID usage codes (page 0x07), plus a
// whole-state keyboard tracker implementing the keepalive contract from
// input.proto. The tables are the browser-code subset of the frontend
// vocabulary in ui/src/keyboardMappings.ts (which keymap.rs mirrors).

import type { InputReportInit } from "@/api/index";

/** HID modifier byte bits, by KeyboardEvent.code. */
export const MODIFIER_BITS: Record<string, number> = {
  ControlLeft: 0x01,
  ShiftLeft: 0x02,
  AltLeft: 0x04,
  MetaLeft: 0x08,
  ControlRight: 0x10,
  ShiftRight: 0x20,
  AltRight: 0x40,
  MetaRight: 0x80,
};

/** HID usage codes for non-modifier keys, by KeyboardEvent.code. */
export const KEY_CODES: Record<string, number> = {
  KeyA: 0x04,
  KeyB: 0x05,
  KeyC: 0x06,
  KeyD: 0x07,
  KeyE: 0x08,
  KeyF: 0x09,
  KeyG: 0x0a,
  KeyH: 0x0b,
  KeyI: 0x0c,
  KeyJ: 0x0d,
  KeyK: 0x0e,
  KeyL: 0x0f,
  KeyM: 0x10,
  KeyN: 0x11,
  KeyO: 0x12,
  KeyP: 0x13,
  KeyQ: 0x14,
  KeyR: 0x15,
  KeyS: 0x16,
  KeyT: 0x17,
  KeyU: 0x18,
  KeyV: 0x19,
  KeyW: 0x1a,
  KeyX: 0x1b,
  KeyY: 0x1c,
  KeyZ: 0x1d,
  Digit1: 0x1e,
  Digit2: 0x1f,
  Digit3: 0x20,
  Digit4: 0x21,
  Digit5: 0x22,
  Digit6: 0x23,
  Digit7: 0x24,
  Digit8: 0x25,
  Digit9: 0x26,
  Digit0: 0x27,
  Enter: 0x28,
  Escape: 0x29,
  Backspace: 0x2a,
  Tab: 0x2b,
  Space: 0x2c,
  Minus: 0x2d,
  Equal: 0x2e,
  BracketLeft: 0x2f,
  BracketRight: 0x30,
  Backslash: 0x31,
  Semicolon: 0x33,
  Quote: 0x34,
  Backquote: 0x35,
  Comma: 0x36,
  Period: 0x37,
  Slash: 0x38,
  CapsLock: 0x39,
  F1: 0x3a,
  F2: 0x3b,
  F3: 0x3c,
  F4: 0x3d,
  F5: 0x3e,
  F6: 0x3f,
  F7: 0x40,
  F8: 0x41,
  F9: 0x42,
  F10: 0x43,
  F11: 0x44,
  F12: 0x45,
  PrintScreen: 0x46,
  ScrollLock: 0x47,
  Pause: 0x48,
  Insert: 0x49,
  Home: 0x4a,
  PageUp: 0x4b,
  Delete: 0x4c,
  End: 0x4d,
  PageDown: 0x4e,
  ArrowRight: 0x4f,
  ArrowLeft: 0x50,
  ArrowDown: 0x51,
  ArrowUp: 0x52,
  NumLock: 0x53,
  NumpadDivide: 0x54,
  NumpadMultiply: 0x55,
  NumpadSubtract: 0x56,
  NumpadAdd: 0x57,
  NumpadEnter: 0x58,
  Numpad1: 0x59,
  Numpad2: 0x5a,
  Numpad3: 0x5b,
  Numpad4: 0x5c,
  Numpad5: 0x5d,
  Numpad6: 0x5e,
  Numpad7: 0x5f,
  Numpad8: 0x60,
  Numpad9: 0x61,
  Numpad0: 0x62,
  NumpadDecimal: 0x63,
  IntlBackslash: 0x64,
  ContextMenu: 0x65,
  Power: 0x66,
  NumpadEqual: 0x67,
  F13: 0x68,
  F14: 0x69,
  F15: 0x6a,
  F16: 0x6b,
  F17: 0x6c,
  F18: 0x6d,
  F19: 0x6e,
  F20: 0x6f,
  F21: 0x70,
  F22: 0x71,
  F23: 0x72,
  F24: 0x73,
  NumpadComma: 0x85,
  IntlRo: 0x87,
  KanaMode: 0x88,
  IntlYen: 0x89,
  Convert: 0x8a,
  NonConvert: 0x8b,
  Lang1: 0x90,
  Lang2: 0x91,
  Lang3: 0x92,
  Lang4: 0x93,
  Lang5: 0x94,
};

/** How the client re-sends held state; see the contract in input.proto
 * (server declares stale and latches after 250 ms of silence). */
const KEEPALIVE_MS = 100;

/** Whole-state keyboard tracker: feed it keydown/keyup codes, it sends a
 * complete KeyboardReport on every change and re-sends the current state
 * every 100 ms while anything is held. Unknown codes are ignored (the
 * caller keeps the browser default for them). */
export class KeyboardTracker {
  private modifier = 0;
  private keys: number[] = []; // press order; HID reports carry at most 6
  private keepalive: ReturnType<typeof setInterval> | null = null;

  constructor(
    private readonly send: (report: InputReportInit) => void,
    /** Fired on every state change, for display. */
    private readonly onChange?: (modifier: number, keys: number[]) => void,
  ) {}

  /** Returns true when the code mapped and the event should be consumed. */
  down(code: string): boolean {
    const bit = MODIFIER_BITS[code];
    if (bit !== undefined) {
      this.modifier |= bit;
    } else {
      const usage = KEY_CODES[code];
      if (usage === undefined) return false;
      if (this.keys.includes(usage)) return true; // browser auto-repeat
      if (this.keys.length >= 6) return true; // rollover limit: swallow, don't report
      this.keys.push(usage);
    }
    this.report();
    return true;
  }

  up(code: string): boolean {
    const bit = MODIFIER_BITS[code];
    if (bit !== undefined) {
      this.modifier &= ~bit;
    } else {
      const usage = KEY_CODES[code];
      if (usage === undefined) return false;
      this.keys = this.keys.filter(k => k !== usage);
    }
    this.report();
    return true;
  }

  /** Empty report: everything up. Call on blur/teardown so keys held when
   * focus left never linger (the server would latch them after 250 ms). */
  releaseAll(): void {
    if (this.modifier === 0 && this.keys.length === 0) return;
    this.modifier = 0;
    this.keys = [];
    this.report();
  }

  private sendState(): void {
    this.send({
      case: "keyboard",
      value: { modifier: this.modifier, keys: new Uint8Array(this.keys) },
    });
  }

  private report(): void {
    this.sendState();
    this.onChange?.(this.modifier, [...this.keys]);
    const held = this.modifier !== 0 || this.keys.length > 0;
    if (held && this.keepalive === null) {
      this.keepalive = setInterval(() => this.sendState(), KEEPALIVE_MS);
    } else if (!held && this.keepalive !== null) {
      clearInterval(this.keepalive);
      this.keepalive = null;
    }
  }
}

const KEY_NAMES = new Map<number, string>(
  Object.entries(KEY_CODES).map(([name, usage]) => [usage, name]),
);

/** Display name for a held HID usage code. */
export function keyName(usage: number): string {
  return KEY_NAMES.get(usage) ?? `0x${usage.toString(16)}`;
}

/** Display names for the set modifier bits. */
export function modifierNames(modifier: number): string[] {
  return Object.entries(MODIFIER_BITS)
    .filter(([, bit]) => modifier & bit)
    .map(([name]) => name);
}
