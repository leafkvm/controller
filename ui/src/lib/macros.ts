import i18n from "i18next";

import { RpcError } from "@/api/errors";
import { FileKind, type FileEntry } from "@/api/gen/files_pb";
import type { RpcSession } from "@/api/session";
import { deleteFile, inlineRead, inlineUpload, listFiles } from "@/api/files";

export const MACRO_DIR = "macros";

export interface MacroEntry {
  path: string;
  name: string;
}

export function macroPath(name: string): string {
  return `${MACRO_DIR}/${name}.rhai`;
}

export function macroName(filename: string): string {
  return filename.replace(/\.rhai$/i, "");
}

export function validateMacroName(
  name: string,
  existing: MacroEntry[] = [],
  currentName?: string,
): string | null {
  const trimmed = name.trim();
  if (!trimmed) return i18n.t("SettingsMacros.Form.Errors.NameRequired");
  if (new TextEncoder().encode(`${trimmed}.rhai`).length > 255)
    return i18n.t("SettingsMacros.Form.Errors.NameTooLong");
  if (
    [...trimmed].some(
      character =>
        character === "/" ||
        character === "\\" ||
        character.charCodeAt(0) < 32 ||
        character.charCodeAt(0) === 127,
    )
  )
    return i18n.t("SettingsMacros.Form.Errors.NameInvalid");
  if (trimmed !== currentName?.trim() && existing.some(entry => entry.name === trimmed))
    return i18n.t("SettingsMacros.Form.Errors.NameExists");
  return null;
}

function toEntry(entry: FileEntry): MacroEntry | null {
  if (entry.kind !== FileKind.REGULAR || !/\.rhai$/i.test(entry.name)) return null;
  return {
    path: `${MACRO_DIR}/${entry.name}`,
    name: macroName(entry.name),
  };
}

export async function listMacros(session: RpcSession): Promise<MacroEntry[]> {
  return (await listFiles(session, MACRO_DIR))
    .map(toEntry)
    .filter((entry): entry is MacroEntry => entry !== null)
    .sort((left, right) => left.name.localeCompare(right.name));
}

export async function readMacro(session: RpcSession, path: string): Promise<string> {
  const result = await inlineRead(session, path, 64 * 1024, () => undefined);
  if (!result.data) throw new Error(i18n.t("SettingsMacros.Errors.ReadFailed", { path }));
  return new TextDecoder().decode(result.data);
}

export async function writeMacro(
  session: RpcSession,
  name: string,
  script: string,
  overwrite: boolean,
): Promise<string> {
  const nameError = validateMacroName(name);
  if (nameError) throw new Error(nameError);
  const path = macroPath(name.trim());
  const blob = new Blob([script], { type: "text/x-rhai" });
  if (blob.size > 16 * 1024) throw new Error(i18n.t("SettingsMacros.Errors.SourceTooLarge"));
  let result;
  try {
    result = await inlineUpload(session, blob, path, 64 * 1024, overwrite, () => undefined);
  } catch (error) {
    if (error instanceof RpcError && error.summary === "destination exists")
      throw new Error(i18n.t("SettingsMacros.Form.Errors.NameExists"));
    throw error;
  }
  if (!result.done) throw new Error(i18n.t("SettingsMacros.Errors.UploadIncomplete", { path }));
  return path;
}

export function deleteMacro(session: RpcSession, path: string): Promise<void> {
  return deleteFile(session, path);
}

export function uniqueMacroName(entries: MacroEntry[], base: string): string {
  const names = new Set(entries.map(entry => entry.name));
  if (!names.has(base)) return base;
  for (let copy = 2; ; copy++) {
    const candidate = `${base} (${copy})`;
    if (!names.has(candidate)) return candidate;
  }
}
