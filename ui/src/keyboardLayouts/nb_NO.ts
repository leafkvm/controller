import { KeyboardLayout } from "../keyboardLayouts"

import { en_US } from "./en_US" // for fallback of keyDisplayMap, modifierDisplayMap, and virtualKeyboard

const name = "Norsk bokmål";
const isoCode = "nb-NO";

export const nb_NO: KeyboardLayout = {
  isoCode: isoCode,
  name: name,
  // TODO need to localize these maps and layouts
  keyDisplayMap: en_US.keyDisplayMap,
  modifierDisplayMap: en_US.modifierDisplayMap,
  virtualKeyboard: en_US.virtualKeyboard
};