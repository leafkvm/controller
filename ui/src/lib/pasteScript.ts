import { canType, type KeyboardLayoutTable } from "@/api/index";

const MAX_SOURCE_BYTES = 16 * 1024;
const MAX_STRING_BYTES = 4096;
const encoder = new TextEncoder();

/**
 * A Rhai string literal. Rhai knows `\"`, `\\`, `\n`, `\r`, `\t`, `\xHH`,
 * `\uHHHH` and `\UHHHHHHHH`, not JSON's `\b`, `\f` or `\/`, and a raw line
 * break ends the string, so `JSON.stringify` is not a safe substitute.
 */
function rhaiString(text: string): string {
  let literal = '"';
  for (const character of text) {
    const code = character.codePointAt(0)!;
    if (code >= 0xd800 && code <= 0xdfff) throw new Error("Paste text has a lone surrogate.");
    if (character === '"' || character === "\\") literal += `\\${character}`;
    else if (character === "\n") literal += "\\n";
    else if (code < 0x20 || code === 0x7f) literal += `\\u${code.toString(16).padStart(4, "0")}`;
    else literal += character;
  }
  return `${literal}"`;
}

/**
 * The server types the text with layout `layoutId` (`keyboard::type`). Characters the
 * layout's table (from the device) lacks are left out, as PasteModal warns; without a
 * table the server refuses the paste if it has any. Rhai strings hold at most 4096 bytes,
 * so the text goes as an array of chunks.
 */
export function pasteScript(
  text: string,
  layoutId: string,
  table: KeyboardLayoutTable | null,
  delay: number,
): string {
  if (!Number.isInteger(delay) || delay < 50 || delay > 65534) {
    throw new Error("Paste delay must be between 50 and 65534 milliseconds.");
  }
  const chunks: string[] = [];
  let chunk = "";
  let chunkBytes = 0;
  let textBytes = 0;
  for (const character of text) {
    if (table && !canType(table, character)) continue;
    const size = encoder.encode(character).length;
    textBytes += size;
    if (textBytes > MAX_SOURCE_BYTES) {
      throw new Error("Paste script exceeds the 16 KiB limit.");
    }
    if (chunkBytes + size > MAX_STRING_BYTES) {
      chunks.push(chunk);
      chunk = "";
      chunkBytes = 0;
    }
    chunk += character;
    chunkBytes += size;
  }
  if (chunk) chunks.push(chunk);
  if (!chunks.length) return "";

  const source = [
    "keyboard::set_tap_speed(20, 20);",
    `keyboard::set_layout(${rhaiString(layoutId)});`,
    `keyboard::set_type_delay(${delay});`,
    `keyboard::type([${chunks.map(rhaiString).join(", ")}]);`,
  ].join("\n");
  if (encoder.encode(source).length > MAX_SOURCE_BYTES) {
    throw new Error("Paste script exceeds the 16 KiB limit.");
  }
  return source;
}
