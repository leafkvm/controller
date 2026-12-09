// Own the control session, media and input pipes together.
import {
  startTerminal,
  type TerminalChannel,
  type TerminalHandlers,
  type TerminalOptions,
} from "./terminal";
import { startHidRedirect, type HidRedirectSession, type WebHidDevice } from "./hid";
import { connectInputWebSocket, type InputSender } from "./input";
import { connectRtMedia } from "./rt-media";
import { RpcSession, type SessionHandlers } from "./session";
import type { MediaSession, MessageChannel, TransportKind } from "./transport";
import { connectWebRtc } from "./webrtc";
import { connectWebSocket } from "./ws";

const CONNECT_TIMEOUT_MS = 15_000;

export interface ConnectOptions {
  baseUrl: string;
  token: string;
  transport: TransportKind;
  media: { video: boolean; audio: boolean };
  handlers?: SessionHandlers;
  signal?: AbortSignal;
}

export interface KvmClient {
  kind: TransportKind;
  session: RpcSession;
  media: MediaSession | null;
  peerConnection: RTCPeerConnection | null;
  openTerminal(
    options: TerminalOptions,
    handlers: TerminalHandlers,
    signal?: AbortSignal,
  ): Promise<TerminalChannel>;
  openInput(onClose?: (reason: string) => void): Promise<InputSender>;
  openHid(device: WebHidDevice, onClose?: () => void): Promise<HidRedirectSession>;
  close(): void;
}

export async function connect(options: ConnectOptions): Promise<KvmClient> {
  const { baseUrl, token } = options;
  const wanted = options.media;
  options.signal?.throwIfAborted();
  const lifetime = new AbortController();
  let session: RpcSession | null = null;
  let media: MediaSession | null = null;
  let peerConnection: RTCPeerConnection | null = null;
  let rtcOpenInput: ((onClose?: (reason: string) => void) => Promise<InputSender>) | null = null;
  let rtcOpenChannel:
    ((label: "terminal" | "hid", signal?: AbortSignal) => Promise<MessageChannel>) | null = null;
  const terminals = new Set<TerminalChannel>();
  const inputs = new Set<InputSender>();
  const hids = new Set<HidRedirectSession>();
  let ready = false;
  let closed = false;
  let failure = "";
  const close = () => {
    if (closed) return;
    closed = true;
    clearTimeout(connectTimer);
    options.signal?.removeEventListener("abort", abort);
    lifetime.abort();
    for (const hid of hids) hid.close();
    hids.clear();
    for (const input of inputs) input.close();
    inputs.clear();
    for (const terminal of terminals) terminal.close();
    terminals.clear();
    media?.stop();
    session?.close();
  };
  const fail = (reason: string) => {
    if (closed) return;
    failure = reason;
    close();
    if (ready) options.handlers?.onClose?.(reason);
  };
  const abort = () => fail("connection cancelled");
  const connectTimer = setTimeout(() => fail("connection timed out"), CONNECT_TIMEOUT_MS);
  options.signal?.addEventListener("abort", abort, { once: true });
  const handlers: SessionHandlers = { ...options.handlers, onClose: fail };

  try {
    if (options.transport === "webrtc") {
      const connection = await connectWebRtc(baseUrl, token, wanted, lifetime.signal);
      media = connection.media;
      peerConnection = connection.pc;
      rtcOpenInput = connection.openInput;
      rtcOpenChannel = connection.openChannel;
      session = new RpcSession(connection.transport, handlers);
    } else {
      const transport = await connectWebSocket(baseUrl, token, { signal: lifetime.signal });
      session = new RpcSession(transport, handlers);
      if (wanted.video || wanted.audio) {
        media = await connectRtMedia(baseUrl, token, wanted, fail, lifetime.signal);
      }
    }
    if (closed) {
      media?.stop();
      session?.close();
      throw new Error(failure || "connection cancelled");
    }
    clearTimeout(connectTimer);
    ready = true;
    return {
      kind: options.transport,
      session,
      media,
      peerConnection,
      openTerminal: async (options, handlers, signal) => {
        if (closed) throw new Error("connection closed");
        const opening = AbortSignal.any([lifetime.signal, ...(signal ? [signal] : [])]);
        const transport = rtcOpenChannel
          ? await rtcOpenChannel("terminal", opening)
          : await connectWebSocket(baseUrl, token, { channel: "terminal", signal: opening });
        if (closed || opening.aborted) {
          transport.close();
          throw new Error("connection closed");
        }
        const terminal = await startTerminal(transport, options, handlers, opening, terminal => {
          terminals.delete(terminal);
        });
        if (closed || opening.aborted || terminal.closed) {
          terminal.close();
          throw new Error("terminal closed while opening");
        }
        terminals.add(terminal);
        return terminal;
      },
      openInput: async onClose => {
        if (closed) throw new Error("connection closed");
        const sender = rtcOpenInput
          ? await rtcOpenInput(onClose)
          : await connectInputWebSocket(baseUrl, token, onClose, lifetime.signal);
        if (closed) {
          sender.close();
          throw new Error("connection closed");
        }
        inputs.add(sender);
        return sender;
      },
      openHid: async (device, onClose) => {
        if (closed) throw new Error("connection closed");
        const transport = rtcOpenChannel
          ? await rtcOpenChannel("hid", lifetime.signal)
          : await connectWebSocket(baseUrl, token, { channel: "hid", signal: lifetime.signal });
        if (closed) {
          transport.close();
          throw new Error("connection closed");
        }
        const session = await startHidRedirect(device, transport, () => {
          hids.delete(session);
          onClose?.();
        });
        if (closed) {
          session.close();
          throw new Error("connection closed");
        }
        hids.add(session);
        return session;
      },
      close,
    };
  } catch (error) {
    close();
    // An await may finish after cancellation assigned a late resource.
    media?.stop();
    session?.close();
    throw failure ? new Error(failure) : error;
  }
}
