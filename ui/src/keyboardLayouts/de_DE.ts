import { KeyboardLayout } from "../keyboardLayouts"

import { en_US } from "./en_US" // for fallback of keyDisplayMap, modifierDisplayMap, and virtualKeyboard

const name = "Deutsch";
const isoCode = "de-DE";

export const keyDisplayMap: Record<string, string> = {
  ...en_US.keyDisplayMap,
  // now override the English keyDisplayMap with German specific keys

  // Combination keys
  CtrlAltDelete: "Strg + Alt + Entf",
  CtrlAltBackspace: "Strg + Alt + ←",

  // German action keys
  AltLeft: "Alt",
  AltRight: "AltGr",
  Backspace: "Rücktaste",
  "(Backspace)": "Rücktaste",
  CapsLock: "Feststelltaste",
  Clear: "Entf",
  ControlLeft: "Strg",
  ControlRight: "Strg",
  Delete: "Entf",
  End: "Ende",
  Enter: "Eingabe",
  Escape: "Esc",
  Home: "Pos1",
  Insert: "Einfg",
  Menu: "Menü",
  MetaLeft: "Meta",
  MetaRight: "Meta",
  PageDown: "Bild ↓",
  PageUp: "Bild ↑",
  ShiftLeft: "Umschalt",
  ShiftRight: "Umschalt",

  // German umlauts and ß
  BracketLeft: "ü",
  "(BracketLeft)": "Ü",
  Semicolon: "ö",
  "(Semicolon)": "Ö",
  Quote: "ä",
  "(Quote)": "Ä",
  Minus: "ß",
  "(Minus)": "?",
  Equal: "´",
  "(Equal)": "`",
  Backslash: "#",
  "(Backslash)": "'",

  // Shifted Numbers
  "(Digit2)": "\"",
  "(Digit3)": "§",
  "(Digit6)": "&",
  "(Digit7)": "/",
  "(Digit8)": "(",
  "(Digit9)": ")",
  "(Digit0)": "=",

  // Additional German symbols
  Backquote: "^",
  "(Backquote)": "°",
  Comma: ",",
  "(Comma)": ";",
  Period: ".",
  "(Period)": ":",
  Slash: "-",
  "(Slash)": "_",

  // Numpad
  NumpadDecimal: "Num ,",
  NumpadEnter: "Num Eingabe",
  NumpadInsert: "Einfg",
  NumpadDelete: "Entf",

  // Modals
  PrintScreen: "Druck",
  ScrollLock: "Rollen",
  "(Pause)": "Unterbr",
}

export const modifierDisplayMap: Record<string, string> = {
  ShiftLeft: "Umschalt (links)",
  ShiftRight: "Umschalt (rechts)",
  ControlLeft: "Strg (links)",
  ControlRight: "Strg (rechts)",
  AltLeft: "Alt",
  AltRight: "AltGr",
  MetaLeft: "Meta (links)",
  MetaRight: "Meta (rechts)",
  AltGr: "AltGr",
} as Record<string, string>;

export const virtualKeyboard = {
  main: {
    default: [
      "CtrlAltDelete AltMetaEscape CtrlAltBackspace",
      "Escape  F1 F2 F3 F4  F5 F6 F7 F8  F9 F10 F11 F12",
      "Backquote Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9 Digit0 Minus Equal Backspace",
      "Tab KeyQ KeyW KeyE KeyR KeyT KeyY KeyU KeyI KeyO KeyP BracketLeft BracketRight",
      "CapsLock KeyA KeyS KeyD KeyF KeyG KeyH KeyJ KeyK KeyL Semicolon Quote Backslash Enter",
      "ShiftLeft KeyZ KeyX KeyC KeyV KeyB KeyN KeyM Comma Period Slash ShiftRight",
      "ControlLeft MetaLeft AltLeft Space AltGr MetaRight Menu ControlRight",
    ],
    shift: [
      "CtrlAltDelete AltMetaEscape CtrlAltBackspace",
      "Escape F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12",
      "(Backquote) (Digit1) (Digit2) (Digit3) (Digit4) (Digit5) (Digit6) (Digit7) (Digit8) (Digit9) (Digit0) (Minus) (Equal) (Backspace)",
      "Tab (KeyQ) (KeyW) (KeyE) (KeyR) (KeyT) (KeyY) (KeyU) (KeyI) (KeyO) (KeyP) (BracketLeft) (BracketRight) (Backslash)",
      "CapsLock (KeyA) (KeyS) (KeyD) (KeyF) (KeyG) (KeyH) (KeyJ) (KeyK) (KeyL) (Semicolon) (Quote) Enter",
      "ShiftLeft (KeyZ) (KeyX) (KeyC) (KeyV) (KeyB) (KeyN) (KeyM) (Comma) (Period) (Slash) ShiftRight",
      "ControlLeft MetaLeft AltLeft Space AltGr MetaRight Menu ControlRight",
    ]
  },
  control: {
    default: [
      "PrintScreen ScrollLock Pause",
      "Insert Home PageUp",
      "Delete End PageDown"
    ],
    shift: [
      "(PrintScreen) ScrollLock (Pause)",
      "Insert Home PageUp",
      "Delete End PageDown"
    ],
  },

  arrows: {
    default: [
      " ArrowUp ",
      "ArrowLeft ArrowDown ArrowRight"],
  },

  numpad: {
    numlocked: [
      "NumLock NumpadDivide NumpadMultiply NumpadSubtract",
      "Numpad7 Numpad8 Numpad9 NumpadAdd",
      "Numpad4 Numpad5 Numpad6",
      "Numpad1 Numpad2 Numpad3 NumpadEnter",
      "Numpad0 NumpadDecimal",
    ],
    default: [
      "NumLock NumpadDivide NumpadMultiply NumpadSubtract",
      "Home ArrowUp PageUp NumpadAdd",
      "ArrowLeft Clear ArrowRight",
      "End ArrowDown PageDown NumpadEnter",
      "NumpadInsert NumpadDelete",
    ],
  }
}

export const de_DE: KeyboardLayout = {
  isoCode: isoCode,
  name: name,
  keyDisplayMap: keyDisplayMap,
  modifierDisplayMap: modifierDisplayMap,
  virtualKeyboard: virtualKeyboard
};