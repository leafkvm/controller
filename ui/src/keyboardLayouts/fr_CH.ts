import { KeyboardLayout } from "../keyboardLayouts"

import { de_CH } from "./de_CH"

const name = "Français de Suisse";
const isoCode = "fr-CH";

const keyDisplayMap = {
  ...de_CH.keyDisplayMap,
  "BracketLeft": "è",
  "BracketLeftShift": "ü",
  "Semicolon": "é",
  "SemicolonShift": "ö",
  "Quote": "à",
  "QuoteShift": "ä",
} as Record<string, string>;

export const fr_CH: KeyboardLayout = {
  isoCode: isoCode,
  name: name,
  keyDisplayMap: keyDisplayMap, 
  // TODO need to localize these maps and layouts
  modifierDisplayMap: de_CH.modifierDisplayMap,
  virtualKeyboard: de_CH.virtualKeyboard
};
