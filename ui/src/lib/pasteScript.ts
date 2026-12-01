import type { KeyboardLayout, KeyCombo, KeyInfo } from "../keyboardLayouts";
import { keys } from "../keyboardMappings";

const MAX_SOURCE_BYTES = 16 * 1024;
const MAX_STRING_BYTES = 4096;
const encoder = new TextEncoder();

function tap(info: KeyInfo): string {
  const names = [
    ...(info.shift ? ["ShiftLeft"] : []),
    ...(info.altRight ? ["AltRight"] : []),
    String(info.key),
  ];
  const usages = names
    .map(name => (keys as Record<string, number>)[name])
    .filter((usage): usage is number => usage !== undefined);
  return usages.length ? `keyboard::tap([${usages.join(",")}]);` : "";
}

function characterSteps(info: KeyCombo, delay: number): string {
  const steps = [];
  if (info.accentKey) steps.push(tap(info.accentKey));
  steps.push(tap(info));
  if (info.deadKey) steps.push(tap({ key: "Space" }));
  return steps.map(step => `${step}wait_ms(${delay});`).join("");
}

/** Generate a layout-specific Rhai function, then pass the text as string literals. */
export function pasteScript(text: string, layout: KeyboardLayout, delay: number): string {
  if (!Number.isInteger(delay) || delay < 50 || delay > 65534) {
    throw new Error("Paste delay must be between 50 and 65534 milliseconds.");
  }
  const mappings = new Map<string, string>();
  const chunks: string[] = [];
  let chunk = "";
  let chunkBytes = 0;
  let textBytes = 0;
  let total = 0;
  for (const character of text) {
    const info = layout.chars[character];
    if (!info?.key) continue;
    total++;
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
    if (!mappings.has(character)) mappings.set(character, characterSteps(info, delay));
  }
  if (chunk) chunks.push(chunk);
  if (!chunks.length) return "";

  // Numeric Unicode cases avoid a second escaping scheme for Rhai character literals.
  const cases = [...mappings].map(
    ([character, steps]) => `${character.codePointAt(0)} => {${steps}},`,
  );
  const source = [
    "keyboard::set_tap_speed(20, 20);",
    "fn paste(text, current, total) { for character in text { switch character.to_int() {",
    ...cases,
    '} current += 1; if current % 10 == 0 || current == total { print("Paste text", current, total); } } current }',
    "let current = 0;",
    ...chunks.map(value => `current = paste(${JSON.stringify(value)}, current, ${total});`),
  ].join("\n");
  if (encoder.encode(source).length > MAX_SOURCE_BYTES) {
    throw new Error("Paste script exceeds the 16 KiB limit.");
  }
  return source;
}
