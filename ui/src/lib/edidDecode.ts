/**
 * Runs the bundled edid-decode WebAssembly build in the browser.
 *
 * The module (`public/edid-decode/edid-decode.js`) is a classic Emscripten
 * bundle that reads a file from its virtual filesystem, writes its report to
 * the `print` / `printErr` hooks and always runs in `--check` mode. It is
 * loaded once, on demand, through a `<script>` tag; every later call reuses the
 * instance.
 */

export interface EdidDecodeResult {
  /** "ok": conforms; "warning": conforms but warns; "fail": failures were
   * reported, or the bytes could not be decoded at all. */
  status: "ok" | "warning" | "fail";
  /** Raw process status: 0 conformant, -2 when failures were reported, -1
   * when the input is not an EDID (wrong length, ...). */
  exitCode: number;
  /** The individual messages behind `status`: the warnings, the failures, or
   * the input error. */
  messages: string[];
  /** Combined stdout + stderr report. */
  output: string;
}

interface EdidDecodeModule {
  ccall(name: string, returnType: "number", argTypes: string[], args: unknown[]): number;
}

interface EdidDecodeFs {
  writeFile(path: string, data: Uint8Array): void;
}

let modulePromise: Promise<EdidDecodeModule> | null = null;
let stdout: string[] = [];
let stderr: string[] = [];

/** Absolute URL of a vendored edid-decode asset, honoring the Vite base. */
function assetUrl(name: string): string {
  // Vite 8 keeps `base` verbatim in BASE_URL (`/static` for the device build),
  // so join with an explicit separator: concatenating produced
  // `/staticedid-decode/...` and the script 404'd.
  const base = import.meta.env.BASE_URL.endsWith("/")
    ? import.meta.env.BASE_URL
    : `${import.meta.env.BASE_URL}/`;
  return `${base}edid-decode/${name}`;
}

const BLOCK_SEPARATOR = "----------------";

/** Drop the leading "edid-decode (hex)" dump the module always prints. */
function stripHexDump(output: string): string {
  if (!output.startsWith("edid-decode (hex):")) return output;
  const end = output.indexOf(BLOCK_SEPARATOR);
  if (end < 0) return output;
  return output.slice(end + BLOCK_SEPARATOR.length).replace(/^\s*\n/, "");
}

function loadModule(): Promise<EdidDecodeModule> {
  if (modulePromise) return modulePromise;
  modulePromise = new Promise<EdidDecodeModule>((resolve, reject) => {
    const globals = window as unknown as Record<string, unknown>;
    globals.Module = {
      locateFile: (path: string) => assetUrl(path),
      print: (text: string) => stdout.push(text),
      printErr: (text: string) => stderr.push(text),
      onRuntimeInitialized: () => resolve(globals.Module as EdidDecodeModule),
      onAbort: (reason: unknown) => reject(new Error(`edid-decode aborted: ${String(reason)}`)),
    };
    const script = document.createElement("script");
    const url = assetUrl("edid-decode.js");
    script.src = url;
    script.async = true;
    script.onerror = () => {
      // A frontend-only deploy can briefly expose index.html before every
      // public asset has arrived. Do not retain that rejected promise: the
      // next check should be able to retry without a full page reload.
      script.remove();
      modulePromise = null;
      reject(new Error(`failed to load edid-decode from ${url}`));
    };
    document.head.appendChild(script);
  });
  return modulePromise;
}

/**
 * Messages of one "Warnings:" / "Failures:" section. The section lists them
 * under "Block N, ...:" / "EDID:" headers, one per two-space-indented line;
 * deeper lines continue the message above.
 */
function sectionMessages(output: string, title: string): string[] {
  const lines = output.split("\n");
  const start = lines.indexOf(`${title}:`);
  if (start < 0) return [];
  const messages: string[] = [];
  for (const line of lines.slice(start + 1)) {
    if (line === "") continue;
    if (!line.startsWith(" ")) {
      // The next section, or the closing "EDID conformity: ..." line.
      if (/^(Block \d+, .*|EDID):$/.test(line)) continue;
      break;
    }
    if (line.startsWith("    ") && messages.length > 0) {
      messages[messages.length - 1] += `\n${line.trim()}`;
    } else {
      messages.push(line.trim());
    }
  }
  return messages;
}

/** Decode EDID bytes with the bundled edid-decode (check mode). */
export async function runEdidDecode(bytes: Uint8Array): Promise<EdidDecodeResult> {
  const module = await loadModule();
  stdout = [];
  stderr = [];
  const fs = (window as unknown as { FS?: EdidDecodeFs }).FS;
  if (!fs) throw new Error("edid-decode filesystem unavailable");
  fs.writeFile("input.edid", bytes);
  const exitCode = module.ccall("parse_edid", "number", ["string"], ["input.edid"]);
  const output = [stdout.join("\n"), stderr.join("\n")]
    .filter(part => part !== "")
    .join("\n")
    .trimEnd();
  const report = stripHexDump(output);
  if (exitCode === 0) {
    const warnings = sectionMessages(report, "Warnings");
    return {
      status: warnings.length ? "warning" : "ok",
      exitCode,
      messages: warnings,
      output: report,
    };
  }
  // Without a "Failures:" section the input itself was refused, and the
  // report is just that error.
  const failures = sectionMessages(report, "Failures");
  const messages = failures.length ? failures : report ? [report.split("\n")[0].trim()] : [];
  return { status: "fail", exitCode, messages, output: report };
}
