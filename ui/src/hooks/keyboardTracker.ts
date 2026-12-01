// Whole-state keyboard tracking for the protobuf input plane.
//
// `InputReport.keyboard` is whole-state by design: there is no per-key
// press/release arm any more (the old HID-RPC `KeypressReportMessage` has
// no successor). The client owns the held set and sends the complete
// report on every change.
//
// KEEPALIVE CONTRACT (input.proto): while ANY key or modifier is held the
// client must re-send the current state every 100 ms. If the server sees
// nothing for 250 ms it releases everything AND LATCHES what was held —
// a latched key is ignored in every later report until one arrives
// without it. Empty reports need no keepalive.
//
// One tracker per page, not per hook instance: `useKeyboard` is called
// from several components at once (video surface, macro bar, paste modal,
// key tapper) and they all drive the same guest keyboard.

import { hidKeyToModifierMask, modifiers } from "@/keyboardMappings";
import { remapModifierMask } from "@/lib/keyboardRemap";

import { useSettingsStore } from "./stores";
import { sendInput } from "./useKvmClient";

const KEEPALIVE_MS = 100;
/** A HID keyboard report carries at most six non-modifier usage codes. */
export const HID_KEY_SLOTS = 6;

export class KeyboardTracker {
  // Keep native modifiers here: browser flags describe the source keys,
  // even when their outgoing modifier bits have been remapped.
  private modifier = 0;
  /** On-screen keys already identify target modifiers and bypass remapping. */
  private targetModifier = 0;
  /** Held non-modifier usage codes, in press order. */
  private keys: number[] = [];
  private keepalive: ReturnType<typeof setInterval> | null = null;
  private listeners = new Set<(modifier: number, keys: number[]) => void>();

  constructor(private readonly mapModifiers: (modifier: number) => number = modifier => modifier) {}

  /** Snapshot of what this client believes is held. */
  get state(): { modifier: number; keys: number[] } {
    return { modifier: this.outputModifier, keys: [...this.keys] };
  }

  private get outputModifier(): number {
    return this.mapModifiers(this.modifier) | this.targetModifier;
  }

  /** Fired after every state change, for local echo. The authoritative
   * view is `Property.keys_down_state`, which the server pushes. */
  subscribe(listener: (modifier: number, keys: number[]) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Press or release one HID usage code. Modifier usages (0xe0-0xe7)
   * fold into the modifier byte; everything else goes in the key buffer.
   * Returns false when the press was swallowed (rollover). */
  press(usage: number, down: boolean): boolean {
    if (!usage) return false;
    const mask = hidKeyToModifierMask[usage] ?? 0;
    if (mask !== 0) {
      if (down) this.modifier |= mask;
      else this.modifier &= ~mask;
    } else if (down) {
      if (this.keys.includes(usage)) return true; // auto-repeat
      if (this.keys.length >= HID_KEY_SLOTS) return false; // rollover: swallow
      this.keys.push(usage);
    } else {
      if (!this.keys.includes(usage)) return true;
      this.keys = this.keys.filter(key => key !== usage);
    }
    this.report();
    return true;
  }

  /** An on-screen modifier sends exactly the key printed on its button. */
  pressTarget(usage: number, down: boolean): boolean {
    const mask = hidKeyToModifierMask[usage] ?? 0;
    if (!mask) return this.press(usage, down);
    if (down) this.targetModifier |= mask;
    else this.targetModifier &= ~mask;
    this.report();
    return true;
  }

  /** Replace the whole held state at once (macros, Ctrl+Alt+Del chords). */
  setState(modifier: number, keys: number[]): void {
    this.modifier = 0;
    this.targetModifier = modifier;
    this.keys = keys.filter(Boolean).slice(0, HID_KEY_SLOTS);
    this.report();
  }

  /**
   * Drop modifiers the browser says are no longer down.
   *
   * Every keyboard and mouse event carries the live modifier flags. A
   * system shortcut can take the keyboard away without blurring the window
   * (macOS Shift+Cmd+5 opens the screenshot overlay while the page stays
   * focused), so the keyups for Shift and Meta never arrive and the guest
   * would see them held forever. The next event of any kind corrects that.
   *
   * Release-only on purpose: synthesizing presses from the flags would,
   * for example, tap Meta on the guest after every Cmd+Tab back into the
   * browser.
   */
  syncModifiers(e: KeyboardEvent | MouseEvent): void {
    let up = 0;
    if (!e.shiftKey) up |= modifiers.ShiftLeft | modifiers.ShiftRight;
    if (!e.ctrlKey) up |= modifiers.ControlLeft | modifiers.ControlRight;
    // Linux browsers report AltGr via getModifierState only, not altKey.
    if (!e.altKey && !e.getModifierState("AltGraph")) {
      up |= modifiers.AltLeft | modifiers.AltRight;
    }
    if (!e.metaKey) up |= modifiers.MetaLeft | modifiers.MetaRight;

    const next = this.modifier & ~up;
    if (next === this.modifier) return;
    console.debug(
      `Releasing modifiers the browser no longer reports: 0x${(this.modifier & up).toString(16)}`,
    );
    this.modifier = next;
    this.report();
  }

  /** Everything up. Call on blur, teardown and before/after a macro: keys
   * still held when focus leaves would otherwise be latched. */
  releaseAll(): void {
    this.modifier = 0;
    this.targetModifier = 0;
    this.keys = [];
    this.report();
  }

  private send(): void {
    sendInput({
      case: "keyboard",
      value: { modifier: this.outputModifier, keys: new Uint8Array(this.keys) },
    });
  }

  private report(): void {
    this.send();
    for (const listener of [...this.listeners]) listener(this.outputModifier, [...this.keys]);

    const held = this.outputModifier !== 0 || this.keys.length > 0;
    if (held && this.keepalive === null) {
      this.keepalive = setInterval(() => this.send(), KEEPALIVE_MS);
    } else if (!held && this.keepalive !== null) {
      clearInterval(this.keepalive);
      this.keepalive = null;
    }
  }
}

/** The page-wide tracker. */
export const keyboardTracker = new KeyboardTracker(modifier =>
  remapModifierMask(modifier, useSettingsStore.getState().keyRemap),
);
