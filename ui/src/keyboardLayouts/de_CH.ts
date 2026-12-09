import { KeyboardLayout } from "../keyboardLayouts"

import { en_US } from "./en_US" // for fallback of keyDisplayMap, modifierDisplayMap, and virtualKeyboard

const name = "Schwiizerdütsch";
const isoCode = "de-CH";

const keyDisplayMap = {
  ...en_US.keyDisplayMap,
  BracketLeft: "è",
  "(BracketLeft)": "ü",
  Semicolon: "é",
  "(Semicolon)": "ö",
  Quote: "à",
  "(Quote)": "ä",
} as Record<string, string>;

export const de_CH: KeyboardLayout = {
  isoCode: isoCode,
  name: name,
  keyDisplayMap: keyDisplayMap, 
  // TODO need to localize these maps and layouts
  modifierDisplayMap: en_US.modifierDisplayMap,
  virtualKeyboard: en_US.virtualKeyboard
};