export interface KeyStroke {
  modifier: number;
  keys: number[];
}
export interface KeyboardLayout {
  isoCode: string;
  name: string;
  // The characters a layout can type come from the device
  // (GET /api/keyboard-layouts/<isoCode>, useKeyboardLayoutTable).
  modifierDisplayMap: Record<string, string>;
  keyDisplayMap: Record<string, string>;
  virtualKeyboard: {
    main: { default: string[]; shift: string[] };
    control?: { default: string[]; shift?: string[] };
    arrows?: { default: string[] };
  };
}

// To add a new layout, create a file like the above and add it to the list
import { cs_CZ } from "@/keyboardLayouts/cs_CZ";
import { de_CH } from "@/keyboardLayouts/de_CH";
import { de_DE } from "@/keyboardLayouts/de_DE";
import { en_US } from "@/keyboardLayouts/en_US";
import { en_UK } from "@/keyboardLayouts/en_UK";
import { es_ES } from "@/keyboardLayouts/es_ES";
import { fr_BE } from "@/keyboardLayouts/fr_BE";
import { fr_CH } from "@/keyboardLayouts/fr_CH";
import { fr_FR } from "@/keyboardLayouts/fr_FR";
import { it_IT } from "@/keyboardLayouts/it_IT";
import { nb_NO } from "@/keyboardLayouts/nb_NO";
import { sv_SE } from "@/keyboardLayouts/sv_SE";

/** A layout without display data of its own yet: the on-screen keyboard
 * shows US key labels. Typing uses the device's table either way. */
function withUsLabels(isoCode: string, name: string): KeyboardLayout {
  return {
    isoCode,
    name,
    keyDisplayMap: en_US.keyDisplayMap,
    modifierDisplayMap: en_US.modifierDisplayMap,
    virtualKeyboard: en_US.virtualKeyboard,
  };
}

export const keyboards: KeyboardLayout[] = [
  cs_CZ,
  withUsLabels("da-DK", "Dansk"),
  de_CH,
  de_DE,
  en_UK,
  en_US,
  es_ES,
  withUsLabels("et-EE", "Eesti"),
  withUsLabels("fi-FI", "Suomi"),
  fr_BE,
  fr_CH,
  fr_FR,
  withUsLabels("hr-HR", "Hrvatski"),
  withUsLabels("hu-HU", "Magyar"),
  withUsLabels("is-IS", "Íslenska"),
  it_IT,
  withUsLabels("lt-LT", "Lietuvių"),
  nb_NO,
  withUsLabels("pt-PT", "Português (Portugal)"),
  withUsLabels("sk-SK", "Slovenčina"),
  withUsLabels("sl-SI", "Slovenščina"),
  sv_SE,
  withUsLabels("tr-TR", "Türkçe"),
];
