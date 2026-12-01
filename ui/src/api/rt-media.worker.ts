// Dedicated Worker for the realtime WebSockets (/api/rt).
//
// Keeps WebSocket framing and cumulative ACKs off the renderer main thread so
// WebGL / Canvas / VideoDecoder stalls do not inflate ACK round-trip times and
// trick the server-side BWE (ws_bwe) into mistaking client render load for
// network congestion.
//
// Video and audio run on two independent WebSocket connections to /api/rt so
// large high-bitrate video frames never head-of-line block audio packets or
// trip the server's AUDIO_INFLIGHT_MAX drop gate via shared in-flight bytes.

import { create, fromBinary, toBinary } from "@bufbuild/protobuf";

import { RtClientMessageSchema, RtServerMessageSchema } from "./gen/realtime_pb";

export type WorkerInMessage =
  | { type: "open"; url: string; token: string; video: boolean; audio: boolean }
  | { type: "send"; buffer: ArrayBuffer }
  | { type: "close" };

export interface TransferredVideoFrame {
  seq: bigint;
  captureSeq: bigint;
  tsUs: bigint;
  codec: number;
  keyframe: boolean;
  dropped: bigint;
  workerRecvMs: number;
  buffer: ArrayBuffer;
  byteOffset: number;
  byteLength: number;
}

export interface TransferredAudioFrame {
  seq: bigint;
  sampleIndex: bigint;
  buffer: ArrayBuffer;
  byteOffset: number;
  byteLength: number;
}

export interface TransferredStreamInfo {
  codec: number;
  fpsNum: number;
  fpsDen: number;
  chroma444: boolean;
}

export type WorkerOutMessage =
  | { type: "open" }
  | { type: "close"; code: number; reason: string }
  | { type: "error"; message: string }
  | { type: "streamInfo"; info: TransferredStreamInfo }
  | { type: "video"; frame: TransferredVideoFrame }
  | { type: "audio"; frame: TransferredAudioFrame };

const OPEN_TIMEOUT_MS = 15_000;
const UNAUTHORIZED_CLOSE_CODE = 4401;
const AUDIO_RECONNECT_INITIAL_MS = 500;
const AUDIO_RECONNECT_MAX_MS = 4_000;

let videoSocket: WebSocket | null = null;
let audioSocket: WebSocket | null = null;
let openTimer: ReturnType<typeof setTimeout> | null = null;
let audioReconnectTimer: ReturnType<typeof setTimeout> | null = null;
let audioReconnectDelayMs = AUDIO_RECONNECT_INITIAL_MS;
let connection: { url: string; token: string; video: boolean; audio: boolean } | null = null;
let closed = true;
let notifiedOpen = false;

interface WorkerScope {
  onmessage: ((event: MessageEvent<WorkerInMessage>) => void) | null;
  postMessage(message: WorkerOutMessage, transfer?: Transferable[]): void;
}

const scope = self as unknown as WorkerScope;

function post(msg: WorkerOutMessage, transfer?: Transferable[]): void {
  if (transfer) {
    scope.postMessage(msg, transfer);
  } else {
    scope.postMessage(msg);
  }
}

function sendAck(ws: WebSocket | null, seq: bigint): void {
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  const msg = create(RtClientMessageSchema, { msg: { case: "ack", value: { seq } } });
  ws.send(toBinary(RtClientMessageSchema, msg));
}

function sendAudioSubscribe(ws: WebSocket): void {
  if (ws.readyState !== WebSocket.OPEN) return;
  const msg = create(RtClientMessageSchema, {
    msg: { case: "subscribe", value: { video: false, audio: true } },
  });
  ws.send(toBinary(RtClientMessageSchema, msg));
}

function clearOpenTimer(): void {
  if (openTimer !== null) {
    clearTimeout(openTimer);
    openTimer = null;
  }
}

function clearAudioReconnectTimer(): void {
  if (audioReconnectTimer !== null) {
    clearTimeout(audioReconnectTimer);
    audioReconnectTimer = null;
  }
}

function detachAndClose(ws: WebSocket | null): void {
  if (!ws) return;
  ws.onopen = ws.onmessage = ws.onclose = ws.onerror = null;
  ws.close();
}

function closeAll(): void {
  closed = true;
  notifiedOpen = false;
  connection = null;
  clearOpenTimer();
  clearAudioReconnectTimer();
  audioReconnectDelayMs = AUDIO_RECONNECT_INITIAL_MS;
  detachAndClose(videoSocket);
  videoSocket = null;
  detachAndClose(audioSocket);
  audioSocket = null;
}

function handleSocketMessage(ws: WebSocket, wsEvent: MessageEvent): void {
  if (!(wsEvent.data instanceof ArrayBuffer)) return;
  const message = fromBinary(RtServerMessageSchema, new Uint8Array(wsEvent.data));
  switch (message.msg.case) {
    case "streamInfo": {
      const info = message.msg.value;
      post({
        type: "streamInfo",
        info: {
          codec: info.codec,
          fpsNum: info.fpsNum,
          fpsDen: info.fpsDen,
          chroma444: info.chroma444,
        },
      });
      break;
    }
    case "video": {
      const frame = message.msg.value;
      sendAck(ws, frame.seq);
      const buf = frame.data.buffer as ArrayBuffer;
      post(
        {
          type: "video",
          frame: {
            seq: frame.seq,
            captureSeq: frame.captureSeq,
            tsUs: frame.tsUs,
            codec: frame.codec,
            keyframe: frame.keyframe,
            dropped: frame.dropped,
            workerRecvMs: Date.now(),
            buffer: buf,
            byteOffset: frame.data.byteOffset,
            byteLength: frame.data.byteLength,
          },
        },
        [buf],
      );
      break;
    }
    case "audio": {
      const frame = message.msg.value;
      sendAck(ws, frame.seq);
      const buf = frame.data.buffer as ArrayBuffer;
      post(
        {
          type: "audio",
          frame: {
            seq: frame.seq,
            sampleIndex: frame.sampleIndex,
            buffer: buf,
            byteOffset: frame.data.byteOffset,
            byteLength: frame.data.byteLength,
          },
        },
        [buf],
      );
      break;
    }
  }
}

function scheduleAudioReconnect(): void {
  if (closed || !connection?.audio || !connection.video || audioReconnectTimer !== null) return;
  const delay = audioReconnectDelayMs;
  audioReconnectDelayMs = Math.min(audioReconnectDelayMs * 2, AUDIO_RECONNECT_MAX_MS);
  audioReconnectTimer = setTimeout(() => {
    audioReconnectTimer = null;
    openAudioSocket();
  }, delay);
}

function openAudioSocket(): void {
  if (closed || !connection?.audio) return;
  clearAudioReconnectTimer();
  detachAndClose(audioSocket);
  const { url, token, video } = connection;
  const isPrimary = !video;
  const ws = new WebSocket(url, ["leafkvm", `leafkvm.token.${token}`]);
  ws.binaryType = "arraybuffer";
  audioSocket = ws;
  if (isPrimary) {
    openTimer = setTimeout(() => {
      if (audioSocket !== ws) return;
      closeAll();
      post({ type: "error", message: "websocket opening timed out" });
    }, OPEN_TIMEOUT_MS);
  }
  ws.onopen = () => {
    if (audioSocket !== ws) return;
    audioReconnectDelayMs = AUDIO_RECONNECT_INITIAL_MS;
    sendAudioSubscribe(ws);
    if (isPrimary) {
      clearOpenTimer();
      if (!notifiedOpen) {
        notifiedOpen = true;
        post({ type: "open" });
      }
    }
  };
  ws.onclose = closeEvent => {
    if (audioSocket !== ws) return;
    audioSocket = null;
    if (isPrimary || closeEvent.code === UNAUTHORIZED_CLOSE_CODE) {
      closeAll();
      post({ type: "close", code: closeEvent.code, reason: closeEvent.reason });
      return;
    }
    scheduleAudioReconnect();
  };
  ws.onerror = () => {
    if (audioSocket !== ws) return;
    if (isPrimary) {
      closeAll();
      post({ type: "error", message: "media websocket failed" });
    }
    // Non-primary audio errors are followed by onclose, which triggers reconnect.
  };
  ws.onmessage = wsEvent => handleSocketMessage(ws, wsEvent);
}

function openVideoSocket(): void {
  if (closed || !connection) return;
  const { url, token } = connection;
  const ws = new WebSocket(url, ["leafkvm", `leafkvm.token.${token}`]);
  ws.binaryType = "arraybuffer";
  videoSocket = ws;
  openTimer = setTimeout(() => {
    if (videoSocket !== ws) return;
    closeAll();
    post({ type: "error", message: "websocket opening timed out" });
  }, OPEN_TIMEOUT_MS);
  ws.onopen = () => {
    if (videoSocket !== ws) return;
    clearOpenTimer();
    if (!notifiedOpen) {
      notifiedOpen = true;
      post({ type: "open" });
    }
    if (connection?.audio && !audioSocket) {
      openAudioSocket();
    }
  };
  ws.onclose = closeEvent => {
    if (videoSocket !== ws) return;
    closeAll();
    post({ type: "close", code: closeEvent.code, reason: closeEvent.reason });
  };
  ws.onerror = () => {
    if (videoSocket !== ws) return;
    closeAll();
    post({ type: "error", message: "media websocket failed" });
  };
  ws.onmessage = wsEvent => handleSocketMessage(ws, wsEvent);
}

scope.onmessage = (event: MessageEvent<WorkerInMessage>) => {
  const msg = event.data;
  switch (msg.type) {
    case "open": {
      closeAll();
      closed = false;
      connection = { url: msg.url, token: msg.token, video: msg.video, audio: msg.audio };
      if (msg.video || !msg.audio) {
        openVideoSocket();
      } else {
        openAudioSocket();
      }
      break;
    }
    case "send":
      if (videoSocket && videoSocket.readyState === WebSocket.OPEN) {
        videoSocket.send(msg.buffer);
      }
      break;
    case "close":
      closeAll();
      break;
  }
};
