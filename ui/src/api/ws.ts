// One WebSocket per application channel. RPC is the default channel.
import { wsUrl, type MessageChannel } from "./transport";
import { notifyUnauthorized } from "./authenticated-http";

/** Private close code shared with the server's websocket_unauthorized. */
const UNAUTHORIZED_CLOSE_CODE = 4401;

/** Browsers cannot set headers on a WebSocket, and a URL ends up in proxy
 * logs, so the token travels as a second offered subprotocol. The server
 * selects only "leafkvm" (WS_PROTOCOL in transport/http.rs). */
function protocols(token: string): string[] {
  return ["leafkvm", `leafkvm.token.${token}`];
}

export interface WsOptions {
  channel?: "rpc" | "input" | "hid" | "terminal";
  subscribe?: boolean;
  signal?: AbortSignal;
}

/** Bound opening even when TCP never reports a failed connection. */
export function openWebSocket(url: URL, token: string, signal?: AbortSignal): Promise<WebSocket> {
  return new Promise<WebSocket>((resolve, reject) => {
    signal?.throwIfAborted();
    const socket = new WebSocket(url, protocols(token));
    socket.binaryType = "arraybuffer";
    // Keep this listener after open: the upgrade succeeds before the
    // server can send its authentication close frame. RPC, media and HID
    // consumers may replace onclose, but must all expire rejected tokens.
    socket.addEventListener("close", event => {
      if (event.code !== UNAUTHORIZED_CLOSE_CODE || signal?.aborted) return;
      const baseUrl = new URL(url);
      baseUrl.protocol = url.protocol === "wss:" ? "https:" : "http:";
      notifyUnauthorized(baseUrl.origin, token);
    });
    const cleanup = () => {
      clearTimeout(timer);
      signal?.removeEventListener("abort", abort);
      socket.onopen = socket.onerror = socket.onclose = null;
    };
    const fail = (reason: string) => {
      cleanup();
      socket.close();
      reject(new Error(reason));
    };
    const abort = () => fail("connection cancelled");
    const timer = setTimeout(() => fail("websocket opening timed out"), 15_000);
    signal?.addEventListener("abort", abort, { once: true });
    socket.onopen = () => {
      cleanup();
      resolve(socket);
    };
    socket.onclose = event => fail(`websocket closed (code ${event.code})`);
    socket.onerror = () => fail("websocket failed");
  });
}

export async function connectWebSocket(
  baseUrl: string,
  token: string,
  options: WsOptions = {},
): Promise<MessageChannel> {
  const url = new URL(wsUrl(baseUrl, "/api/ws"));
  url.searchParams.set("channel", options.channel ?? "rpc");
  if (options.subscribe === false) url.searchParams.set("subscribe", "false");
  const socket = await openWebSocket(url, token, options.signal);
  let closed = false;
  const finish = (reason?: string) => {
    if (closed) return;
    closed = true;
    socket.onmessage = socket.onclose = socket.onerror = null;
    socket.close();
    if (reason) transport.onClose?.(reason);
  };
  const transport: MessageChannel = {
    kind: "websocket",
    get closed() {
      return closed;
    },
    send: frame => {
      if (closed || socket.readyState !== WebSocket.OPEN) throw new Error("websocket closed");
      if (
        frame.byteLength > 1024 * 1024 ||
        socket.bufferedAmount + frame.byteLength > 4 * 1024 * 1024
      ) {
        finish("channel send buffer exceeded");
        throw new Error("channel send buffer exceeded");
      }
      socket.send(frame as Uint8Array<ArrayBuffer>);
    },
    close: () => finish(),
    onFrame: null,
    onClose: null,
  };
  socket.onmessage = event => {
    if (event.data instanceof ArrayBuffer) transport.onFrame?.(new Uint8Array(event.data));
  };
  socket.onclose = event => finish(event.reason || `websocket closed (code ${event.code})`);
  socket.onerror = () => finish("websocket failed");
  return transport;
}
