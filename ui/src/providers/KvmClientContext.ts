import { createContext, useContext } from "react";

import type { AuthRateLimitError, AuthResult } from "@/api/auth";

export interface KvmClientContextValue {
  /** Server base URL this provider dials; "" = same origin. */
  baseUrl: string;
  /** Whether a token is stored (not whether it is still valid). */
  hasToken: boolean;
  /** The bearer token itself ("" when signed out). Needed by the file
   * store's HTTP transfer plane (`api/files.ts`), which authenticates per
   * request rather than riding the open session. */
  token: string;
  tier: string | null;
  /** How the token was granted ("open_access" | "approval" | "password");
   * null when it was not recorded. */
  loginMethod: string | null;
  /** Store a freshly minted token and (re)connect with it. */
  applyToken: (granted: AuthResult) => void;
  /** Revoke the token on the device and forget it here; the provider
   * drops to "unauthenticated". */
  signOut: () => Promise<void>;
  /** Reset the retry budget and dial again — the overlay's "try again". */
  retry: () => void;
  /** POST /api/auth/password. Resolves to null on success or when
   * withdrawn, else the error. */
  authenticateWithPassword: (password: string) => Promise<string | AuthRateLimitError | null>;
  /** POST /api/auth/manual: parks until somebody at the device approves,
   * rejects, or the request expires. */
  requestManualApproval: () => Promise<string | AuthRateLimitError | null>;
  /** Withdraw a pending sign-in (password or manual) and its dialog. */
  cancelSignIn: () => void;
  manualApprovalPending: boolean;
}

export const KvmClientContext = createContext<KvmClientContextValue | null>(null);

export function useKvmClientContext(): KvmClientContextValue {
  const value = useContext(KvmClientContext);
  if (!value) throw new Error("useKvmClientContext must be used inside <KvmClientProvider>");
  return value;
}
