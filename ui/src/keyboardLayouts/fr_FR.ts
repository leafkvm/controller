import { KeyboardLayout } from "../keyboardLayouts"

import { en_US } from "./en_US" // for fallback of keyDisplayMap, modifierDisplayMap, and virtualKeyboard

const name = "Français";
const isoCode = "fr-FR";

export const fr_FR: KeyboardLayout = {
  isoCode: isoCode,
  name: name,
  // TODO need to localize these maps and layouts
  keyDisplayMap: en_US.keyDisplayMap, 
  modifierDisplayMap: en_US.modifierDisplayMap,
  virtualKeyboard: en_US.virtualKeyboard
};