// Owns the protobuf session lifecycle: token -> connect() -> property
// burst -> HID pipe -> reconnect. Everything it produces lands in the
// module-level stores (`@/hooks/useKvmClient`, `@/hooks/useProperty`), so
// consumers never need this context to *read* anything; the context only
// carries the imperative bits (authenticate, retry, sign out) that belong
// to the mounted provider.
//
// Mount it once, around the device route.

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { AuthRateLimitError, type AuthResult } from "@/api/auth";
import { KvmClientContext, type KvmClientContextValue } from "@/providers/KvmClientContext";
import { onUnauthorized } from "@/api/authenticated-http";
import { httpUrl } from "@/api/transport";
import { setDownloadCookie } from "@/api/files";
import { connect, manualAuth, passwordAuth, type KvmClient } from "@/api/index";
import {
  useSettingsStore,
  useMacroActivityStore,
  useHidStore,
  useKeyTapperStore,
} from "@/hooks/stores";
import { MacroPhase } from "@/api/gen/input_pb";
import { useKeyTapperEngine } from "@/hooks/useKeyTapper";
import notifications from "@/notifications";
import { keyboardTracker } from "@/hooks/keyboardTracker";
import { request, tierAllows, useKvmConnection } from "@/hooks/useKvmClient";
import { dispatchKvmEvent, useProperty, usePropertyStore } from "@/hooks/useProperty";

/** Where the access token, its tier and how it was granted are kept between page loads. The
 * new server has no cookie session: every transport presents a bearer
 * token minted by /api/auth/password or /api/auth/manual. */
const TOKEN_KEY = "leafkvm.token";
const TIER_KEY = "leafkvm.tier";
const LOGIN_METHOD_KEY = "leafkvm.login_method";

/** How this browser labels itself in the device's token list and in the
 * on-screen approval dialog. */
const CLIENT_NAME = "browser";

/** Retry budget before the connection is declared failed and the overlay
 * offers a manual "try again" (the old UI used 15 × 1 s). */
const MAX_ATTEMPTS = 15;
const RETRY_BASE_MS = 1000;
const RETRY_MAX_MS = 5000;

function clearMacroActivity() {
  useMacroActivityStore.getState().clear();
  useHidStore.getState().setPasteModeEnabled(false);
  useKeyTapperStore.getState().setActive(false);
}

export function KvmClientProvider({
  baseUrl,
  children,
}: {
  readonly baseUrl: string;
  readonly children: ReactNode;
}) {
  const transport = useSettingsStore(state => state.kvmTransport);
  useKeyTapperEngine();
  useEffect(
    () =>
      useMacroActivityStore.subscribe(state => {
        const ours = !!state.current && state.current.executionId === state.localRun?.executionId;
        useHidStore.getState().setPasteModeEnabled(ours && state.localRun?.kind === "paste");
        useHidStore.getState().setPastePaused(ours && state.current?.phase === MacroPhase.PAUSED);
      }),
    [],
  );

  const [token, setToken] = useState(() => localStorage.getItem(TOKEN_KEY) ?? "");
  const [loginMethod, setLoginMethod] = useState(() => localStorage.getItem(LOGIN_METHOD_KEY));
  // Plain <a href> downloads authenticate with this cookie; it follows the
  // token, so clearing the credentials removes it too.
  useEffect(() => setDownloadCookie(token), [token]);
  const [attempt, setAttempt] = useState(0);
  const [manualApprovalPending, setManualApprovalPending] = useState(false);
  const pendingAuth = useRef<AbortController | null>(null);
  /** Consecutive failures since the last successful connect. */
  const failures = useRef(0);
  const previousTransport = useRef(transport);
  /** The encoder mode the current WebRTC connection was built under. */
  const dialedMode = useRef<number | undefined>(undefined);

  const setStatus = useKvmConnection(state => state.setStatus);
  const setClient = useKvmConnection(state => state.setClient);
  const setInput = useKvmConnection(state => state.setInput);
  const setTier = useKvmConnection(state => state.setTier);
  const setStreams = useKvmConnection(state => state.setStreams);
  const tier = useKvmConnection(state => state.tier);

  const clearCredentials = useCallback(() => {
    localStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem(TIER_KEY);
    localStorage.removeItem(LOGIN_METHOD_KEY);
    failures.current = 0;
    setTier(null);
    setLoginMethod(null);
    setToken("");
  }, [setTier]);

  useEffect(
    () =>
      onUnauthorized((rejectedBaseUrl, rejectedToken) => {
        // A late response from an old session must not clear newly issued credentials.
        if (httpUrl(rejectedBaseUrl, "/") !== httpUrl(baseUrl, "/") || rejectedToken !== token)
          return;
        const stored = localStorage.getItem(TOKEN_KEY);
        if (stored !== null && stored !== rejectedToken) return;
        clearCredentials();
        setStatus("unauthenticated", "This device rejected the stored credentials");
      }),
    [baseUrl, token, clearCredentials, setStatus],
  );

  useEffect(() => {
    if (previousTransport.current !== transport) {
      previousTransport.current = transport;
      failures.current = 0;
    }
    const sessionTier = token ? localStorage.getItem(TIER_KEY) : null;
    setTier(sessionTier);
    if (!token) {
      setStatus("unauthenticated", "Sign in to this device to start a session");
      return;
    }

    let disposed = false;
    let lost = false;
    const controller = new AbortController();
    let client: KvmClient | null = null;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;

    const giveUpOrRetry = (reason: string) => {
      if (disposed || lost) return;
      if (useKvmConnection.getState().status === "unauthenticated") return;
      lost = true;
      failures.current += 1;
      if (failures.current >= MAX_ATTEMPTS) {
        setStatus("failed", reason);
        return;
      }
      const delay = Math.min(RETRY_BASE_MS * failures.current, RETRY_MAX_MS);
      setStatus("reconnecting", reason);
      retryTimer = setTimeout(() => setAttempt(value => value + 1), delay);
    };

    const open = async () => {
      setStatus(
        failures.current === 0 ? "connecting" : "reconnecting",
        failures.current === 0
          ? "Connecting to device..."
          : `Reconnecting (attempt ${failures.current + 1})...`,
      );
      // A new session re-sends the whole burst; stale values would
      // otherwise be read as current between connect and burst.
      usePropertyStore.getState().clear();

      try {
        client = await connect({
          baseUrl,
          signal: controller.signal,
          token,
          transport,
          media: { video: true, audio: true },
          handlers: {
            onProperty: property => usePropertyStore.getState().apply(property),
            onEvent: event => {
              if (disposed || lost) return;
              if (event.event.case === "macroEvent") {
                const macro = event.event.value;
                if (macro.message !== undefined) {
                  if (
                    macro.curStep !== undefined &&
                    macro.allStep !== undefined &&
                    macro.allStep > 0
                  ) {
                    if (macro.paste) {
                      useMacroActivityStore.getState().apply(macro);
                    } else {
                      notifications.progress(macro.message, macro.curStep, macro.allStep, {
                        id: `macro-progress-${macro.executionId}`,
                      });
                    }
                  } else {
                    notifications.info(macro.message);
                  }
                } else {
                  useMacroActivityStore.getState().apply(macro);
                  if (macro.phase === MacroPhase.FAILED && macro.error) {
                    notifications.error(macro.error);
                  }
                }
              }
              dispatchKvmEvent(event);
            },
            onClose: reason => {
              if (disposed || lost) return;
              const input = useKvmConnection.getState().input;
              setClient(null);
              clearMacroActivity();
              setInput(null);
              setStreams(null, null);
              keyboardTracker.releaseAll();
              input?.close();
              client?.close();
              giveUpOrRetry(reason || "connection lost");
            },
          },
        });
      } catch (e) {
        if (disposed || lost) return;
        const reason = e instanceof Error ? e.message : String(e);
        giveUpOrRetry(reason);
        return;
      }

      if (disposed || lost) {
        client.close();
        return;
      }

      failures.current = 0;
      setClient(client);
      setStatus("connected", "");

      const stream = client.media?.stream ?? null;
      setStreams(
        stream && stream.getVideoTracks().length > 0
          ? new MediaStream(stream.getVideoTracks())
          : null,
        stream && stream.getAudioTracks().length > 0
          ? new MediaStream(stream.getAudioTracks())
          : null,
      );

      // The dedicated HID pipe. Failing to open it is not fatal — input
      // still rides the subscribed session (see `sendInput`).
      if (!tierAllows(sessionTier, "control")) return;
      try {
        const sender = await client.openInput(reason => {
          console.warn("input pipe closed:", reason);
          if (!disposed) setInput(null);
        });
        if (disposed || lost) sender.close();
        else setInput(sender);
      } catch (e) {
        console.warn("failed to open the HID input pipe", e);
      }
    };

    const onPageHide = () => {
      disposed = true;
      client?.close();
      controller.abort();
    };
    window.addEventListener("pagehide", onPageHide);

    void open();

    return () => {
      window.removeEventListener("pagehide", onPageHide);
      disposed = true;
      controller.abort();
      if (retryTimer !== null) clearTimeout(retryTimer);
      keyboardTracker.releaseAll();
      useKvmConnection.getState().input?.close();
      client?.close();
      setInput(null);
      setClient(null);
      clearMacroActivity();
      setStreams(null, null);
      usePropertyStore.getState().clear();
    };
  }, [baseUrl, token, transport, attempt, setClient, setInput, setStatus, setStreams, setTier]);

  // A mode change reaches WebRTC only through a new peer connection: the
  // server picks BWE and pacer when it builds one. The first value a
  // session sees (the property store is cleared per dial) is the mode it
  // was dialed under; a later change re-dials.
  const encoderMode = useProperty("encoderConfig")?.mode;
  useEffect(() => {
    if (encoderMode === undefined) {
      dialedMode.current = undefined;
    } else if (dialedMode.current === undefined) {
      dialedMode.current = encoderMode;
    } else if (dialedMode.current !== encoderMode && transport === "webrtc") {
      // The re-dial clears the property store, so encoderMode goes
      // undefined and the first branch resets dialedMode.
      setAttempt(value => value + 1);
    }
  }, [encoderMode, transport]);

  const applyToken = useCallback((granted: AuthResult) => {
    const method = granted.login_method ?? null;
    localStorage.setItem(TOKEN_KEY, granted.token);
    localStorage.setItem(TIER_KEY, granted.tier);
    if (method === null) localStorage.removeItem(LOGIN_METHOD_KEY);
    else localStorage.setItem(LOGIN_METHOD_KEY, method);
    useKvmConnection.getState().setTier(granted.tier);
    failures.current = 0;
    setLoginMethod(method);
    setToken(granted.token);
    setAttempt(value => value + 1);
  }, []);

  const signOut = useCallback(async () => {
    // Revoke first, while the session that carries the token is still
    // open: `logout` names no token, it drops the one it arrives on. The
    // local half runs either way — a device that is unreachable, or a
    // token it has already forgotten, must not leave this browser stuck
    // holding credentials it cannot use.
    const outcome = await request({ case: "logout", value: {} }, { quiet: true });
    if (!outcome.ok) console.warn("could not revoke the token on the device:", outcome.error);
    clearCredentials();
  }, [clearCredentials]);

  const retry = useCallback(() => {
    failures.current = 0;
    setAttempt(value => value + 1);
  }, []);

  const authenticateWithPassword = useCallback(
    async (password: string) => {
      pendingAuth.current?.abort();
      const controller = new AbortController();
      pendingAuth.current = controller;
      try {
        const result = await passwordAuth(baseUrl, password, CLIENT_NAME, controller.signal);
        applyToken(result);
        return null;
      } catch (e) {
        if (controller.signal.aborted) return null;
        if (e instanceof AuthRateLimitError) return e;
        return e instanceof Error ? e.message : String(e);
      } finally {
        if (pendingAuth.current === controller) pendingAuth.current = null;
      }
    },
    [baseUrl, applyToken],
  );

  const requestManualApproval = useCallback(async () => {
    pendingAuth.current?.abort();
    const controller = new AbortController();
    pendingAuth.current = controller;
    setManualApprovalPending(true);
    try {
      const result = await manualAuth(baseUrl, CLIENT_NAME, controller.signal);
      applyToken(result);
      return null;
    } catch (e) {
      if (controller.signal.aborted) return null;
      if (e instanceof AuthRateLimitError) return e;
      return e instanceof Error ? e.message : String(e);
    } finally {
      if (pendingAuth.current === controller) pendingAuth.current = null;
      setManualApprovalPending(false);
    }
  }, [baseUrl, applyToken]);

  const cancelSignIn = useCallback(() => {
    pendingAuth.current?.abort();
    pendingAuth.current = null;
    setManualApprovalPending(false);
  }, []);

  const value = useMemo<KvmClientContextValue>(
    () => ({
      baseUrl,
      hasToken: token !== "",
      token,
      tier,
      loginMethod,
      applyToken,
      signOut,
      retry,
      authenticateWithPassword,
      requestManualApproval,
      cancelSignIn,
      manualApprovalPending,
    }),
    [
      baseUrl,
      token,
      tier,
      loginMethod,
      applyToken,
      signOut,
      retry,
      authenticateWithPassword,
      requestManualApproval,
      cancelSignIn,
      manualApprovalPending,
    ],
  );

  return <KvmClientContext.Provider value={value}>{children}</KvmClientContext.Provider>;
}
