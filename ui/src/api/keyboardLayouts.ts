// GET /api/keyboard-layouts/<id>: one keyboard layout's typing table, the
// one the server's keyboard::type uses (crates/leafkvm-server/src/input/
// layouts.rs, generated from the Windows layouts in Unicode CLDR).
import { authenticatedFetch } from "./authenticated-http";
import { httpUrl } from "./transport";

/** One key tap: a `KeyboardEvent.code` name and the modifiers held for it:
 * left Shift, right Alt (AltGr; Windows, Linux) or left Alt (Option; macOS). */
export interface KeyTap {
  key: string;
  shift?: boolean;
  altRight?: boolean;
  altLeft?: boolean;
}

/** The characters a layout can type, each with its taps: one key, or a
 * dead key and then the key (or Space) it combines with. */
export interface KeyboardLayoutTable {
  /** With its OS suffix: `de-DE-win`, `de-DE-linux`, `de-DE-mac`. */
  id: string;
  /** The OS's name for the layout. */
  name: string;
  /** Where the table comes from (CLDR file, xkeyboard-config layout). */
  source: string;
  chars: Record<string, KeyTap[]>;
}

export async function keyboardLayoutTable(
  baseUrl: string,
  token: string,
  id: string,
): Promise<KeyboardLayoutTable> {
  const url = httpUrl(baseUrl, `/api/keyboard-layouts/${encodeURIComponent(id)}`);
  const response = await authenticatedFetch(baseUrl, token, url);
  if (!response.ok) throw new Error(`keyboard layout ${id}: HTTP ${response.status}`);
  return (await response.json()) as KeyboardLayoutTable;
}

/** Whether the layout can type `character` (own entries only). */
export function canType(table: KeyboardLayoutTable, character: string): boolean {
  return Object.prototype.hasOwnProperty.call(table.chars, character);
}
