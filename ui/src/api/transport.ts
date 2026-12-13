// Transport boundary: one logical channel carries whole binary messages.
//
// RPC, input and terminal protocols each own their message schema. How
// frames map onto the wire (WebSocket messages, fragmented WebRTC data
// channel messages) is each implementation's business; RpcSession never
// knows which one it is running on.

import type { Chroma444Sink } from "./chroma444";

export type TransportKind = "websocket" | "webrtc";

export interface MessageChannel {
  readonly kind: TransportKind;
  /** A failure may arrive between opening and attaching the session. */
  readonly closed: boolean;
  send(frame: Uint8Array): void;
  close(): void;
  /** Exactly one protocol consumer sets these after connect. */
  onFrame: ((frame: Uint8Array) => void) | null;
  onClose: ((reason: string) => void) | null;
}

/** Direct visible <canvas> sink for transports that decode video via WebCodecs
 * instead of feeding a MediaStream video track to <video>. */
export interface VideoCanvasSink {
  mount(
    host: HTMLElement,
    onActive: (active: boolean) => void,
    onChroma444Active?: (active: boolean) => void,
    /** 4:4:4 looks like it is lagging or dropping frames in this browser. */
    onChroma444Lagging?: (lagging: boolean) => void,
  ): () => void;
  /** Invoke `cb` once after the next decoded frame (4:2:0 or 4:4:4) presents. */
  onceNextFrame(cb: () => void): () => void;
  /** Call `cb` with every decoded frame, before it is shown, until the
   * returned function is called. `carrier`: a double-width Chroma444
   * carrier, whose left half is the picture. The frame stays the sink's:
   * copy what is needed at once, do not keep or close it. */
  onFrame(cb: (frame: VideoFrame, carrier: boolean) => void): () => void;
}

/** Live media coming out of a transport: WebRTC delivers real RTP tracks in
 * `stream`, while the WebSocket realtime plane decodes video directly onto
 * `videoCanvas` (4:2:0) or `chroma444` (4:4:4) and places only audio in `stream`. */
export interface MediaSession {
  readonly stream: MediaStream;
  /** Chroma444 4:4:4 rendering (chroma444.ts), laid over the video box while it
   * has frames; null when this client/transport does not decode Chroma444. */
  readonly chroma444: Chroma444Sink | null;
  /** Direct rAF-coalesced 4:2:0 canvas sink (WebSocket transport). */
  readonly videoCanvas?: VideoCanvasSink | null;
  /** Implementation-specific counters for display; polled by the UI. */
  stats(): Record<string, string | number>;
  stop(): void;
}

/** Server base URL ("" = same origin) + path -> absolute http(s) URL. */
export function httpUrl(baseUrl: string, path: string): string {
  return new URL(path, baseUrl === "" ? window.location.origin : baseUrl).toString();
}

/** Same, for WebSocket endpoints (http -> ws, https -> wss). */
export function wsUrl(baseUrl: string, path: string): string {
  const url = new URL(path, baseUrl === "" ? window.location.origin : baseUrl);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  return url.toString();
}
