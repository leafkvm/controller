// The plain-JSON auth endpoints (see server http.rs): password -> token
// and the screen-confirmed manual grant. Both return the same shape.
// Plus /api/status, the only route that answers without a token.
// Failures throw `RpcError` (the server's JSON Error body).

export interface AuthResult {
  token: string;
  tier: string;
  /** How it was granted: "open_access", "approval" or "password". Absent
   * from older devices. */
  login_method?: string | null;
}

/** GET /api/status: what a browser may know before it has a token. A
 * device signs in by approval on its screen, by password, or either of the
 * two, unless Open Access lets everyone in:
 * `openAccess`: every request is granted at once;
 * `approval`: sign-ins can be approved on the device screen (/api/auth/manual);
 * `passwordAuth`: some tier has a password to sign in with (/api/auth/password);
 * `manualAuth`: a request without a password can succeed now (Open Access,
 * or approval with the screen connected);
 * (`openAccess` and `approval` are absent from older devices;)
 * `language` is the device's configured UI language, null when it is set
 * to "auto" and the browser's own detection should stand. */
export interface DeviceStatus {
  ok: boolean;
  passwordAuth: boolean;
  manualAuth: boolean;
  openAccess?: boolean;
  approval?: boolean;
  language: string | null;
  httpsEnabled: boolean;
}

/** Structured throttling information; the UI translates the message. */
export class AuthRateLimitError extends Error {
  constructor(readonly retryAfterSeconds: number) {
    super("Too many login attempts");
    this.name = "AuthRateLimitError";
  }
}

function retryDelay(response: Response, payload: unknown): number {
  const header = response.headers.get("Retry-After");
  if (header !== null && header.trim() !== "") {
    const seconds = Number(header);
    if (Number.isFinite(seconds)) {
      if (seconds >= 0) return Math.max(1, Math.ceil(seconds));
    } else {
      const date = Date.parse(header);
      if (Number.isFinite(date)) return Math.max(1, Math.ceil((date - Date.now()) / 1000));
    }
  }
  const seconds =
    payload !== null && typeof payload === "object" && "retryAfterSeconds" in payload
      ? payload.retryAfterSeconds
      : undefined;
  return typeof seconds === "number" && Number.isFinite(seconds) && seconds > 0
    ? Math.ceil(seconds)
    : 10;
}

async function postJson(url: string, body: unknown, signal?: AbortSignal): Promise<AuthResult> {
  const response = await fetch(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
    signal,
  });
  if (response.status === 429) {
    const payload = await response.json().catch(() => ({}));
    throw new AuthRateLimitError(retryDelay(response, payload));
  }
  if (!response.ok) throw await RpcError.fromHttp(response);
  return (await response.json()) as AuthResult;
}

import type { TierName } from "@/lib/accessTiers";

import { RpcError } from "./errors";
import { httpUrl } from "./transport";

/** GET /api/status: needs no token. Also doubles as a liveness probe —
 * any answer at all means the daemon is serving. */
export async function deviceStatus(baseUrl: string, signal?: AbortSignal): Promise<DeviceStatus> {
  const response = await fetch(httpUrl(baseUrl, "/api/status"), { signal, cache: "no-store" });
  if (!response.ok) throw await RpcError.fromHttp(response);
  return (await response.json()) as DeviceStatus;
}

/** POST /api/auth/password: password -> persistent token, for the tier the
 * password belongs to, at once (with or without approval on). */
export function passwordAuth(
  baseUrl: string,
  password: string,
  name: string,
  signal?: AbortSignal,
): Promise<AuthResult> {
  return postJson(httpUrl(baseUrl, "/api/auth/password"), { password, name }, signal);
}

/** POST /api/auth/manual: parks until the person at the device approves or
 * rejects the on-screen dialog (where `tier`, the tier asked for, is
 * preselected). Abort the signal to withdraw the dialog. With Open Access
 * on, the device grants it at once: `tier`, or full without one. Refused
 * while approval is off. */
export function manualAuth(
  baseUrl: string,
  name: string,
  signal?: AbortSignal,
  tier?: TierName,
): Promise<AuthResult> {
  return postJson(
    httpUrl(baseUrl, "/api/auth/manual"),
    tier === undefined ? { name } : { name, tier },
    signal,
  );
}
