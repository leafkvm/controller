// The live protobuf session: one module-level store holding whatever
// `KvmClientProvider` most recently connected, plus the request/input
// helpers every consumer goes through.
//
// Deliberately a store rather than a React context: settings pages, plain
// helper functions and zustand actions all need to reach the session, and
// only the *lifecycle* (connect, retry, auth) is React's business — that
// part lives in `@/providers/KvmClientProvider`.
//
// Read properties with `@/hooks/useProperty`; this file is transport,
// requests, failure reporting and HID input.

import { create as createMessage, type MessageInitShape } from "@bufbuild/protobuf";
import { create } from "zustand";
import i18n from "i18next";

import type { InputReportInit, InputSender, KvmClient } from "@/api/index";
import { InputReportSchema, MacroPhase } from "@/api/gen/input_pb";
import { ErrorCode } from "@/api/gen/common_pb";
import { describeError, errorText, RpcError } from "@/api/errors";
import { RequestSchema, type Response } from "@/api/gen/proto_pb";
import notifications from "@/notifications";
import { useMacroActivityStore, type PendingMacroActivity } from "@/hooks/stores";
import { macroActivityLabel } from "@/lib/macroActivity";

/** Where the connection is, as the video overlays understand it. */
export type ConnectionStatus =
  /** Nothing attempted yet (no provider mounted). */
  | "idle"
  /** No usable token: the user has to authenticate before we can dial. */
  | "unauthenticated"
  /** First attempt in flight. */
  | "connecting"
  /** Session open, on-connect property burst delivered. */
  | "connected"
  /** Lost; a retry is scheduled or in flight. */
  | "reconnecting"
  /** Gave up after the retry budget, or a fatal error. */
  | "failed";

export interface KvmConnectionState {
  client: KvmClient | null;
  /** Dedicated fire-and-forget HID pipe (see `KvmClient.openInput`). */
  input: InputSender | null;
  status: ConnectionStatus;
  /** Progress or error text for the connection overlays. */
  message: string;
  /** Privilege tier of the token in use ("read_only" | "control" | "full"). */
  tier: string | null;
  /** Bumped on every successful (re)connect. Effects that must re-run
   * against a fresh session (initial reads, `request_property` polls)
   * take this as a dependency instead of poking at transport internals. */
  generation: number;
  videoStream: MediaStream | null;
  audioStream: MediaStream | null;

  setClient: (client: KvmClient | null) => void;
  setInput: (input: InputSender | null) => void;
  setStatus: (status: ConnectionStatus, message?: string) => void;
  setTier: (tier: string | null) => void;
  setStreams: (video: MediaStream | null, audio: MediaStream | null) => void;
}

export const useKvmConnection = create<KvmConnectionState>(set => ({
  client: null,
  input: null,
  status: "idle",
  message: "",
  tier: null,
  generation: 0,
  videoStream: null,
  audioStream: null,

  setClient: client =>
    set(state => ({
      client,
      generation: client ? state.generation + 1 : state.generation,
    })),
  setInput: input => set({ input }),
  setStatus: (status, message = "") => set({ status, message }),
  setTier: tier => set({ tier }),
  setStreams: (videoStream, audioStream) => set({ videoStream, audioStream }),
}));

/** `true` once the session is open and the property burst has landed. */
export function useIsConnected(): boolean {
  return useKvmConnection(state => state.status === "connected");
}

export type AccessTier = "read_only" | "control" | "full";

/** UI capabilities mirror the server tiers; unknown credentials grant no actions. */
export function tierAllows(tier: string | null, required: AccessTier): boolean {
  const levels: Record<AccessTier, number> = { read_only: 0, control: 1, full: 2 };
  return (
    tier !== null &&
    Object.prototype.hasOwnProperty.call(levels, tier) &&
    levels[tier as AccessTier] >= levels[required]
  );
}

export function useKvmAccess() {
  const tier = useKvmConnection(state => state.tier);
  return { tier, canControl: tierAllows(tier, "control"), canAdmin: tierAllows(tier, "full") };
}

export function useKvmStatus(): ConnectionStatus {
  return useKvmConnection(state => state.status);
}

const AS_PEER_STATE: Record<ConnectionStatus, RTCPeerConnectionState> = {
  idle: "new",
  unauthenticated: "closed",
  connecting: "connecting",
  connected: "connected",
  reconnecting: "disconnected",
  failed: "failed",
};

/** The session status in the RTCPeerConnectionState vocabulary the status
 * cards and `fieldset disabled` guards were written against, so those keep
 * working now that there is not always a peer connection. */
export function useConnectionState(): RTCPeerConnectionState {
  return useKvmConnection(state => AS_PEER_STATE[state.status]);
}

/** Re-run key for "do this once per session" effects. Changes on every
 * successful (re)connect; 0 means nothing has ever connected. */
export function useSessionGeneration(): number {
  return useKvmConnection(state => state.generation);
}

/** The session outside React (zustand actions, imperative helpers). */
export function getSession() {
  return useKvmConnection.getState().client?.session ?? null;
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/**
 * Uniform request result. A failure carries the wire `Error` fields:
 * `message` (what failed), `detail` (why) and `code`, plus `error`, the
 * two as one text to show. `code` is UNSPECIFIED unless the client can
 * act on it (e.g. MEDIA_BUSY: confirm, retry with `force`); a request
 * that got no answer at all is UNAVAILABLE.
 */
export type RpcOutcome<T> = { ok: true; value: T } | RpcFailure;

export interface RpcFailure {
  ok: false;
  error: string;
  message: string;
  detail: string;
  code: ErrorCode;
}

export function rpcFailure(
  message: string,
  detail = "",
  code: ErrorCode = ErrorCode.UNSPECIFIED,
): RpcFailure {
  return { ok: false, error: describeError(message, detail), message, detail, code };
}

/**
 * How a caller deals with failure. By default a failed request is
 * reported globally (`reportFailure`): the caller only checks `ok` when it
 * has something of its own to do, such as undoing local state.
 */
export interface RequestOptions {
  /** Browser-only origin of shared keyboard playback. Never sent to the server. */
  activity?: { kind: PendingMacroActivity["kind"]; name?: string };
  /** Codes the caller handles itself; any other failure is still
   * reported. */
  handles?: readonly ErrorCode[];
  /** The caller handles every failure: it shows the error inline, or the
   * request runs in the background and a failure is not the user's
   * business. */
  quiet?: boolean;
}

/**
 * One `Request.req` arm in *init* shape, i.e. plain objects:
 *
 *   { case: "reboot", value: { mode: RebootMode.LOADER } }
 *
 * Init shape rather than the decoded message type so call sites never
 * have to `create(SomeRequestSchema, …)` — `request()` does that.
 */
export type RequestArmInit = Extract<
  MessageInitShape<typeof RequestSchema>["req"],
  { case: string }
>;

type ResponseArm = Extract<Response["resp"], { case: string }>;
export type ResponseCase = Exclude<ResponseArm["case"], "error">;
export type ResponseValue<C extends ResponseCase> = Extract<ResponseArm, { case: C }>["value"];

/** A failure under `options` goes to `reportFailure` unless the caller
 * said it deals with it. Returns the outcome, for chaining. */
export function settle<T>(outcome: RpcOutcome<T>, options: RequestOptions = {}): RpcOutcome<T> {
  if (!outcome.ok && !options.quiet && !options.handles?.includes(outcome.code)) {
    reportFailure(outcome);
  }
  return outcome;
}

async function send(
  arm: RequestArmInit,
  options: RequestOptions = {},
): Promise<RpcOutcome<Response>> {
  const session = getSession();
  if (!session) return rpcFailure("not connected", "", ErrorCode.UNAVAILABLE);
  let pending: PendingMacroActivity | null = null;
  if (arm.case === "runMacro" && !arm.value.dryRun) {
    const state = useMacroActivityStore.getState();
    const active = state.current
      ? state.localRun?.executionId === state.current.executionId
        ? state.localRun
        : null
      : state.pending;
    if (state.current || state.pending) {
      const status =
        state.pending && !state.current
          ? "Starting"
          : state.current?.phase === MacroPhase.PAUSED
            ? "Paused"
            : "Running";
      return rpcFailure(
        active
          ? i18n.t("MacroActivity.Busy", {
              activity: macroActivityLabel(active),
              state: i18n.t(`MacroActivity.${status}`),
            })
          : i18n.t("MacroActivity.AnotherUserBusy"),
        "",
        ErrorCode.BUSY,
      );
    }
    pending = {
      kind: options.activity?.kind ?? (arm.value.paste ? "paste" : "macro"),
      name:
        options.activity?.name ??
        (arm.value.source?.case === "path"
          ? arm.value.source.value
              .split("/")
              .pop()!
              .replace(/\.rhai$/, "")
          : ""),
    };
    useMacroActivityStore.setState({ pending, startedAt: Date.now() });
  }
  try {
    const response = await session.request(createMessage(RequestSchema, { req: arm }).req);
    if (response.resp.case === "error") {
      const { message, detail, code } = response.resp.value;
      if (pending && `${message} ${detail}`.includes("already running")) {
        return rpcFailure(i18n.t("MacroActivity.AnotherUserBusy"), "", ErrorCode.BUSY);
      }
      return rpcFailure(message || "request failed", detail, code);
    }
    if (
      pending &&
      getSession() === session &&
      response.resp.case === "runMacro" &&
      response.resp.value.executionId
    ) {
      useMacroActivityStore.setState({
        localRun: { ...pending, executionId: response.resp.value.executionId },
      });
    }
    return { ok: true, value: response };
  } finally {
    if (pending && useMacroActivityStore.getState().pending === pending) {
      useMacroActivityStore.setState({ pending: null });
    }
  }
}

/**
 * Send one `Request` arm and normalize the answer.
 *
 * Never rejects: a closed transport, a timeout and a server `Error` all
 * come back as `{ ok: false, … }`, and are reported unless `options` say
 * otherwise. Success with no payload (every `set_property`, every bare
 * ack) is `{ ok: true, value: response }` with
 * `response.resp.case === undefined`.
 */
export async function request(
  arm: RequestArmInit,
  options?: RequestOptions,
): Promise<RpcOutcome<Response>> {
  return settle(await send(arm, options), options);
}

/**
 * `request()` for the arms that answer with a payload: unwraps the
 * expected `Response` arm, or fails if the server answered with a
 * different one (which would be a protocol bug).
 *
 *   const r = await requestValue({ case: "listFiles", value: { path: "media" } }, "listFiles");
 *   if (r.ok) console.log(r.value.entries);
 */
export async function requestValue<C extends ResponseCase>(
  arm: RequestArmInit,
  expect: C,
  options?: RequestOptions,
): Promise<RpcOutcome<ResponseValue<C>>> {
  const outcome = await send(arm, options);
  if (!outcome.ok) return settle(outcome, options);
  const resp = outcome.value.resp;
  if (resp.case !== expect) {
    return settle(
      rpcFailure(`expected ${expect} in response, got ${resp.case ?? "nothing"}`),
      options,
    );
  }
  return { ok: true, value: resp.value as ResponseValue<C> };
}

// ---------------------------------------------------------------------------
// Failures
// ---------------------------------------------------------------------------

/**
 * Tell the user something failed: one toast, the same heading for every
 * action, the error text under it. Identical failures in a row share
 * the toast. A request that got no answer is not reported while the
 * connection is down: the connection overlay already says so.
 *
 * Takes a failed outcome, an `RpcError`, or anything thrown.
 */
export function reportFailure(failure: RpcFailure | unknown): void {
  let text: string;
  let code: ErrorCode = ErrorCode.UNSPECIFIED;
  if (isRpcFailure(failure)) {
    text = failure.error;
    code = failure.code;
  } else if (failure instanceof RpcError) {
    text = failure.message;
    code = failure.code;
  } else {
    text = errorText(failure);
  }
  if (code === ErrorCode.UNAVAILABLE && useKvmConnection.getState().status !== "connected") {
    return;
  }
  notifications.failure(i18n.t("Errors.OperationFailed"), text, { id: `failure:${text}` });
}

function isRpcFailure(value: unknown): value is RpcFailure {
  return (
    typeof value === "object" &&
    value !== null &&
    (value as RpcFailure).ok === false &&
    typeof (value as RpcFailure).error === "string"
  );
}

/**
 * Run a multi-step action whose steps throw (file transfers, helpers
 * that throw `RpcError`) and report whatever it throws. Resolves to the
 * action's value, or `undefined` once the failure has been reported.
 */
export async function runAction<T>(action: () => Promise<T>): Promise<T | undefined> {
  try {
    return await action();
  } catch (error) {
    reportFailure(error);
    return undefined;
  }
}

/** The last resort: an `RpcError` nobody caught (a thrown request
 * failure in an event handler) is reported like any other. Other
 * rejections are bugs, not failures to show; they stay on the console. */
export function installGlobalErrorReporting(): void {
  window.addEventListener("unhandledrejection", event => {
    if (event.reason instanceof RpcError) {
      event.preventDefault();
      reportFailure(event.reason);
    }
  });
}

// ---------------------------------------------------------------------------
// HID input
// ---------------------------------------------------------------------------

/**
 * Fire-and-forget HID report. Prefers the dedicated input pipe (second
 * input WebSocket / `input*` data channels) and falls back to the
 * subscribed session so reports still land if the pipe failed to open.
 * No id, no response, no error reporting — by design.
 */
export function sendInput(report: InputReportInit): void {
  const { input, client, tier } = useKvmConnection.getState();
  if (!tierAllows(tier, "control")) return;
  if (input) {
    input.send(report);
    return;
  }
  client?.session.sendInput(createMessage(InputReportSchema, { report }));
}

/** Whether HID reports currently have somewhere to go. */
export function canSendInput(): boolean {
  const { input, client, tier } = useKvmConnection.getState();
  return tierAllows(tier, "control") && (input !== null || client !== null);
}
