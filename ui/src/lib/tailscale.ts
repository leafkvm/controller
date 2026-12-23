// Mainland China zones, including tzdata's backward-compatible aliases.
const chinaTimezones = new Set([
  "Asia/Shanghai",
  "Asia/Urumqi",
  "Asia/Chongqing",
  "Asia/Chungking",
  "Asia/Harbin",
  "Asia/Kashgar",
  "PRC",
]);

export function showTailscaleAcceleration(
  timezone: string | undefined,
  language: string | undefined,
  wlanCountry: string | undefined,
): boolean {
  // Simplified Chinese is stored/resolved as zh-Hans in this UI.
  const simplifiedChinese = language === "zh-CN" || language === "zh-Hans";
  return (
    wlanCountry === "CN" ||
    (timezone !== undefined && chinaTimezones.has(timezone) && simplifiedChinese)
  );
}

// ---- Login server ----------------------------------------------------------
// Same rules as the device screen (leafkvm-gui main_ui.rs).

/** Tailscale's own coordination server, the CLI's default. */
export const TAILSCALE_LOGIN_SERVER = "https://controlplane.tailscale.com";

/**
 * A login server as typed: trimmed, `https://` when no scheme is given, no
 * trailing slash; or why it cannot be used.
 */
export function normalizeLoginServer(
  input: string,
): { url: string } | { error: "empty" | "invalid" } {
  const trimmed = input.trim();
  if (trimmed === "") return { error: "empty" };
  const url = trimmed.includes("://") ? trimmed : `https://${trimmed}`;
  const rest = url.startsWith("https://")
    ? url.slice("https://".length)
    : url.startsWith("http://")
      ? url.slice("http://".length)
      : null;
  if (rest === null) return { error: "invalid" };
  const host = rest.split(/[/?#]/)[0];
  if (host === "" || host.startsWith(":") || /\s/.test(url)) return { error: "invalid" };
  return { url: url.replace(/\/+$/, "") };
}

/** Whether two login servers are the same; "" is the official one. */
export function sameLoginServer(a: string, b: string): boolean {
  const canonical = (url: string) => {
    const lower = url.replace(/\/+$/, "").toLowerCase();
    return lower === "" || lower === "https://login.tailscale.com" ? TAILSCALE_LOGIN_SERVER : lower;
  };
  return canonical(a) === canonical(b);
}

/** The prefs' ControlURL when it is not the official server, else "". */
export function customLoginServer(controlUrl: string | undefined): string {
  return !controlUrl || sameLoginServer(controlUrl, "") ? "" : controlUrl;
}

/**
 * The command that logs in to `target` ("" for the official server). The
 * official server while it is the one in use stays a plain `tailscale up`,
 * which keeps every setting. Anything else takes `tailscale login`:
 * `tailscale up` refuses while any setting differs from its default (a
 * custom server included) unless all of them are repeated, whereas `login`
 * starts from a fresh profile, so Accept Routes and Accept DNS are passed
 * along.
 */
export function tailscaleLoginArgs(
  target: string,
  current: string,
  prefs?: { acceptRoutes: boolean; acceptDns: boolean },
): string[] {
  if (sameLoginServer(target, "") && sameLoginServer(current, "")) return ["up"];
  const args = ["login", `--login-server=${target || TAILSCALE_LOGIN_SERVER}`];
  if (prefs) {
    args.push(`--accept-routes=${prefs.acceptRoutes}`, `--accept-dns=${prefs.acceptDns}`);
  }
  return args;
}
