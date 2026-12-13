// Media over plain WebSocket: the realtime plane (GET /api/rt,
// realtime.proto). Video is decoded with WebCodecs and presented directly on
// a rAF-coalesced <canvas> (4:2:0) or Chroma444Sink WebGL canvas (4:4:4),
// avoiding offscreen canvas.captureStream() copies and VRAM buildup. Audio is
// decoded into an AudioContext MediaStreamDestination.
//
// Protocol obligations implemented here (see realtime.proto): explicit
// subscribe (with this browser's decode capability), cumulative acks (the server sizes its send window from them
// and closes clients that never ack), keyframe requests on decoder
// trouble, and surfacing `dropped` / capture_seq gaps as stats.
//
// Chroma444 uses the same decoder. Its output is one double-width Haar
// carrier, reconstructed by Chroma444Sink without frame pairing.

import { create, toBinary, type MessageInitShape } from "@bufbuild/protobuf";

import { notifyUnauthorized } from "./authenticated-http";
import { RtClientMessageSchema } from "./gen/realtime_pb";
import { VideoCodec } from "./gen/video_pb";
import { Chroma444Sink } from "./chroma444";
import { CODEC_STRINGS, detectCapability, type Capability } from "./video-capability";
import { wsUrl, type MediaSession, type VideoCanvasSink } from "./transport";
import type {
  TransferredAudioFrame,
  TransferredStreamInfo,
  TransferredVideoFrame,
  WorkerInMessage,
  WorkerOutMessage,
} from "./rt-media.worker";

/** Private close code shared with the server's websocket_unauthorized. */
const UNAUTHORIZED_CLOSE_CODE = 4401;
/** Cap in-flight VideoDecoder + Worker->Main IPC backlog so slow decoders
 * (including Firefox where decodeQueueSize drops before GPU output fires)
 * drop stale frames and resync on a fresh IDR instead of accumulating latency. */
const MAX_DECODE_QUEUE = 18;
const MAX_DECODE_LAG_MS = 350;
/** Keyframe requests while one is awaited back off exponentially from MIN to
 * MAX and start over once a keyframe is decoded. Every request makes the
 * shared encoder emit an IDR for all viewers, and on a slow link the IDR takes
 * longer than MIN to arrive: asking again at a fixed pace would pile more
 * IDRs onto the link that is already behind. The stream is TCP, so a retry
 * is only a safety net for an IDR discarded here or withheld by the server;
 * MAX bounds how long such a wedge can last. */
const KEYFRAME_REQUEST_MIN_MS = 400;
const KEYFRAME_REQUEST_MAX_MS = 3_200;
/** Fall back to 2D canvas if a lost WebGL2 context does not restore within 3 s. */
const CONTEXT_LOST_FALLBACK_MS = 3_000;
/** Cap AudioDecoder backlog and AudioContext future scheduling so suspended or
 * slow audio cannot accumulate unbounded AudioBufferSourceNode objects. */
const MAX_AUDIO_DECODE_QUEUE = 10;
const MAX_AUDIO_LEAD_SECS = 0.25;
/** Outcome-oriented 4:4:4 health check: after a 1 s warmup, each 1 s window
 * is bad if the browser is lagging (>100 ms), dropping >35% of frames or
 * overflowing its decoder. It only raises a hint for the user (who decides
 * whether to turn 4:4:4 off). Two bad windows in a row raise it, so about 2 s
 * of trouble; it takes five good ones in a row to withdraw it, so that it
 * does not flicker while the load hovers around the limit. */
const CHROMA444_LAG_BAD_WINDOWS = 2;
const CHROMA444_LAG_GOOD_WINDOWS = 5;
const CHROMA444_WARMUP_MS = 1_000;
const CHROMA444_EVAL_WINDOW_MS = 1_000;
/** Windows with fewer frames (a static screen) say nothing either way. */
const CHROMA444_MIN_EVAL_FRAMES = 10;
const CHROMA444_MAX_LAG_MS = 100;
const CHROMA444_MAX_DROP_RATIO = 0.35;

export interface RtMediaOptions {
  video: boolean;
  audio: boolean;
}

function openRtWorker(
  url: URL,
  token: string,
  options: RtMediaOptions,
  signal?: AbortSignal,
): Promise<Worker> {
  return new Promise<Worker>((resolve, reject) => {
    signal?.throwIfAborted();
    const worker = new Worker(new URL("./rt-media.worker.ts", import.meta.url), {
      type: "module",
    });
    const notifyIfUnauthorized = (code: number) => {
      if (code !== UNAUTHORIZED_CLOSE_CODE || signal?.aborted) return;
      const originUrl = new URL(url);
      originUrl.protocol = url.protocol === "wss:" ? "https:" : "http:";
      notifyUnauthorized(originUrl.origin, token);
    };
    const cleanup = () => {
      signal?.removeEventListener("abort", abort);
      worker.onmessage = worker.onerror = null;
    };
    const fail = (reason: string) => {
      cleanup();
      worker.postMessage({ type: "close" } satisfies WorkerInMessage);
      worker.terminate();
      reject(new Error(reason));
    };
    const abort = () => fail("connection cancelled");
    signal?.addEventListener("abort", abort, { once: true });
    worker.onerror = event => fail(event.message || "media worker failed");
    worker.onmessage = (event: MessageEvent<WorkerOutMessage>) => {
      const msg = event.data;
      if (msg.type === "open") {
        cleanup();
        resolve(worker);
      } else if (msg.type === "close") {
        notifyIfUnauthorized(msg.code);
        fail(`websocket closed (code ${msg.code})`);
      } else if (msg.type === "error") {
        fail(msg.message);
      }
    };
    worker.postMessage({
      type: "open",
      url: url.toString(),
      token,
      video: options.video,
      audio: options.audio,
    } satisfies WorkerInMessage);
  });
}

export async function connectRtMedia(
  baseUrl: string,
  token: string,
  options: RtMediaOptions,
  onClose?: (reason: string) => void,
  signal?: AbortSignal,
): Promise<MediaSession> {
  const url = new URL(wsUrl(baseUrl, "/api/rt"));
  const capability = await detectCapability("websocket");
  const worker = await openRtWorker(url, token, options, signal);
  try {
    const originUrl = new URL(url);
    originUrl.protocol = url.protocol === "wss:" ? "https:" : "http:";
    const fail = (reason: string) => {
      session.stop();
      onClose?.(reason);
    };
    const session = new RtSession(
      worker,
      options,
      capability,
      (code, reason) => {
        if (code === UNAUTHORIZED_CLOSE_CODE && !signal?.aborted) {
          notifyUnauthorized(originUrl.origin, token);
        }
        fail(reason || `media websocket closed (code ${code})`);
      },
      fail,
    );
    return session;
  } catch (error) {
    worker.postMessage({ type: "close" } satisfies WorkerInMessage);
    worker.terminate();
    throw error;
  }
}

interface AnnexBDecoderConfig extends VideoDecoderConfig {
  avc?: { format: "annexb" | "avc" };
  hevc?: { format: "annexb" | "hevc" };
}

interface ParsedStreamConfig {
  codecString: string;
  width?: number;
  height?: number;
}

class BitReader {
  private bitPos = 0;
  constructor(private readonly data: Uint8Array) {}
  readBits(n: number): number {
    let v = 0;
    for (let i = 0; i < n; i++) {
      const byteIdx = this.bitPos >> 3;
      if (byteIdx >= this.data.length) return v;
      const bit = (this.data[byteIdx] >> (7 - (this.bitPos & 7))) & 1;
      v = (v << 1) | bit;
      this.bitPos++;
    }
    return v >>> 0;
  }
  readUe(): number {
    let zeros = 0;
    while (this.bitPos < this.data.length * 8 && this.readBits(1) === 0) {
      zeros++;
      if (zeros > 31) return 0;
    }
    if (zeros === 0) return 0;
    return ((1 << zeros) - 1 + this.readBits(zeros)) >>> 0;
  }
}

/** Strip Annex-B emulation prevention bytes (00 00 03 -> 00 00) from a NAL body. */
function unescapeRbsp(data: Uint8Array, start: number, maxBytes: number): Uint8Array {
  const out = new Uint8Array(maxBytes);
  let w = 0;
  let zeros = 0;
  for (let i = start; i < data.length && w < maxBytes; i++) {
    const b = data[i];
    if (zeros === 2 && b === 3) {
      zeros = 0;
      continue;
    }
    if (zeros >= 2 && b === 1) break;
    out[w++] = b;
    zeros = b === 0 ? zeros + 1 : 0;
  }
  return out.subarray(0, w);
}

function reverseBits32(v: number): number {
  let r = 0;
  for (let i = 0; i < 32; i++) {
    r = (r << 1) | (v & 1);
    v >>>= 1;
  }
  return r >>> 0;
}

/** Extract exact RFC 6381 codec string + coded dimensions from an Annex-B keyframe SPS. */
function parseKeyFrameConfig(codec: VideoCodec, data: Uint8Array): ParsedStreamConfig | null {
  for (let i = 0; i + 4 < data.length; i++) {
    let nalStart = -1;
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1) {
      nalStart = i + 3;
    } else if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 0 && data[i + 3] === 1) {
      nalStart = i + 4;
    }
    if (nalStart < 0 || nalStart + 2 >= data.length) continue;

    if (codec === VideoCodec.H264) {
      const nalType = data[nalStart] & 0x1f;
      if (nalType === 7 && nalStart + 3 < data.length) {
        const rbsp = unescapeRbsp(data, nalStart + 1, 3);
        if (rbsp.length === 3) {
          const hex = (b: number) => b.toString(16).toUpperCase().padStart(2, "0");
          return { codecString: `avc1.${hex(rbsp[0])}${hex(rbsp[1])}${hex(rbsp[2])}` };
        }
      }
    } else if (codec === VideoCodec.H265) {
      const nalType = (data[nalStart] >> 1) & 0x3f;
      if (nalType === 33) {
        const rbsp = unescapeRbsp(data, nalStart + 2, 64);
        if (rbsp.length >= 13) {
          const r = new BitReader(rbsp);
          r.readBits(4); // sps_video_parameter_set_id
          const maxSubLayersMinus1 = r.readBits(3);
          r.readBits(1); // sps_temporal_id_nesting_flag

          const profileSpace = r.readBits(2);
          const tierFlag = r.readBits(1);
          const profileIdc = r.readBits(5);
          const compat = r.readBits(32);
          const constraintBytes = [
            r.readBits(8),
            r.readBits(8),
            r.readBits(8),
            r.readBits(8),
            r.readBits(8),
            r.readBits(8),
          ];
          const levelIdc = r.readBits(8);

          if (maxSubLayersMinus1 > 0) {
            const subProfilePresent: number[] = [];
            const subLevelPresent: number[] = [];
            for (let j = 0; j < maxSubLayersMinus1; j++) {
              subProfilePresent.push(r.readBits(1));
              subLevelPresent.push(r.readBits(1));
            }
            for (let j = maxSubLayersMinus1; j < 8; j++) {
              r.readBits(2);
            }
            for (let j = 0; j < maxSubLayersMinus1; j++) {
              if (subProfilePresent[j]) {
                r.readBits(32);
                r.readBits(32);
                r.readBits(24);
              }
              if (subLevelPresent[j]) r.readBits(8);
            }
          }

          r.readUe(); // sps_seq_parameter_set_id
          const chromaFormatIdc = r.readUe();
          if (chromaFormatIdc === 3) r.readBits(1); // separate_colour_plane_flag
          const picWidth = r.readUe();
          const picHeight = r.readUe();
          let width = picWidth;
          let height = picHeight;
          if (r.readBits(1) === 1) {
            const left = r.readUe();
            const right = r.readUe();
            const top = r.readUe();
            const bottom = r.readUe();
            const subW = chromaFormatIdc === 1 || chromaFormatIdc === 2 ? 2 : 1;
            const subH = chromaFormatIdc === 1 ? 2 : 1;
            width = picWidth - (left + right) * subW;
            height = picHeight - (top + bottom) * subH;
          }

          const space = ["", "A", "B", "C"][profileSpace];
          const tier = tierFlag !== 0 ? "H" : "L";
          const compatHex = reverseBits32(compat).toString(16).toUpperCase();
          let lastConstraint = 5;
          while (lastConstraint > 0 && constraintBytes[lastConstraint] === 0) lastConstraint--;
          let constraints = "";
          for (let c = 0; c <= lastConstraint; c++) {
            constraints += "." + constraintBytes[c].toString(16).toUpperCase().padStart(2, "0");
          }
          return {
            codecString: `hev1.${space}${profileIdc}.${compatHex}.${tier}${levelIdc}${constraints}`,
            width: width > 0 ? width : undefined,
            height: height > 0 ? height : undefined,
          };
        }
      }
    }
    i = nalStart;
  }
  return null;
}

class RtSession implements MediaSession {
  readonly stream: MediaStream;
  /** WebSocket renders both 4:2:0 and 4:4:4 onto the single unified videoCanvas. */
  readonly chroma444: Chroma444Sink | null = null;
  readonly videoCanvas: VideoCanvasSink | null;

  private glSink: Chroma444Sink | null = null;
  private canvas: HTMLCanvasElement;
  private ctx: CanvasRenderingContext2D | null = null;
  private canvasHost: HTMLElement | null = null;
  private canvasMounted = false;
  private canvasActive = false;
  private onCanvasActive: ((active: boolean) => void) | null = null;
  private chroma444Active = false;
  private onChroma444Active: ((active: boolean) => void) | null = null;
  private chroma444Lagging = false;
  private onChroma444Lagging: ((lagging: boolean) => void) | null = null;
  private pendingFrame: VideoFrame | null = null;
  private rafId: number | null = null;
  private nextFrameCallbacks = new Set<() => void>();
  private frameListeners = new Set<(frame: VideoFrame, carrier: boolean) => void>();
  private decoder: VideoDecoder | null = null;
  private configuredCodec: VideoCodec | null = null;
  private configuredCodecString: string | null = null;
  private awaitingKeyframe = true;

  private audioCtx: AudioContext | null = null;
  private audioDecoder: AudioDecoder | null = null;
  private playhead = 0;

  private info: TransferredStreamInfo | null = null;
  private counters = {
    videoFrames: 0,
    audioPackets: 0,
    dropped: 0n,
    captureGaps: 0,
    decodeErrors: 0,
    decodeOverflows: 0,
  };
  private lastCaptureSeq = -1n;
  private lastVideoRecvMs: number | null = null;
  private lastVideoTsMs: number | null = null;
  private jitterMs = 0;
  private decodeStartMs = new Map<number, number>();
  private decodeDelayMs = 0;
  private hasDecodeDelay = false;
  private ipcLagMs = 0;
  private lastKeyframeReqMs = -Infinity;
  private keyframeBackoffMs = KEYFRAME_REQUEST_MIN_MS;
  private contextLostSinceMs: number | null = null;
  /** Set for the rest of the session once 4:4:4 cannot be rendered at all
   * (renderer failure); the stream is then re-subscribed without it. */
  private chroma444Disabled = false;
  private chroma444DisabledReason: string | null = null;
  private chroma444StartedMs: number | null = null;
  private evalWindowStartMs: number | null = null;
  private evalWindowReceived = 0;
  private evalWindowPresentedStart = 0;
  private evalWindowOverflowsStart = 0;
  private lagBadWindows = 0;
  private lagGoodWindows = 0;
  private lagReason: string | null = null;
  /** Decoder configuration the lag verdict was collected for. */
  private lagEvalKey: string | null = null;
  private stopped = false;
  private readonly onVisibilityChange = () => this.handleVisibilityChange();
  private readonly onAudioGesture = () => this.handleAudioGesture();
  private audioGestureAttached = false;

  constructor(
    private readonly worker: Worker,
    private readonly options: RtMediaOptions,
    private readonly capability: Capability,
    private readonly onSocketClose: (code: number, reason: string) => void,
    private readonly onSocketError: (message: string) => void,
  ) {
    if (options.video) {
      const sink = new Chroma444Sink({ desynchronized: false });
      if (!sink.stopped) {
        this.glSink = sink;
        this.canvas = sink.canvas;
        sink.onActiveChange = active => {
          this.setChroma444Active(active);
          if (active) this.setCanvasActive(true);
        };
        sink.onFailed = reason => {
          if (!this.stopped) this.disableChroma444(reason);
        };
        sink.onContextRestored = () => {
          this.contextLostSinceMs = null;
          if (!this.stopped && this.info) {
            this.requestKeyframeThrottled(performance.now());
          }
        };
      } else {
        sink.close();
        this.canvas = document.createElement("canvas");
        this.ctx = this.canvas.getContext("2d", { alpha: false });
      }
    } else {
      this.canvas = document.createElement("canvas");
    }
    this.videoCanvas = options.video
      ? {
          mount: (host, onActive, onChroma444Active, onChroma444Lagging) => {
            this.canvas.className = "h-full w-full object-contain";
            host.appendChild(this.canvas);
            this.canvasHost = host;
            this.canvasMounted = true;
            this.onCanvasActive = onActive;
            this.onChroma444Active = onChroma444Active ?? null;
            this.onChroma444Lagging = onChroma444Lagging ?? null;
            onActive(this.canvasActive);
            onChroma444Active?.(this.chroma444Active);
            onChroma444Lagging?.(this.chroma444Lagging);
            return () => {
              this.canvasMounted = false;
              this.canvasHost = null;
              this.onCanvasActive = null;
              this.onChroma444Active = null;
              this.onChroma444Lagging = null;
              this.dropPendingFrame();
              this.canvas.remove();
              // Keep canvasActive / chroma444Active: the sink only reports
              // changes, so a later mount must be told the current state.
              onActive(false);
              onChroma444Active?.(false);
              onChroma444Lagging?.(false);
            };
          },
          onceNextFrame: cb => {
            this.nextFrameCallbacks.add(cb);
            return () => this.nextFrameCallbacks.delete(cb);
          },
          onFrame: cb => {
            this.frameListeners.add(cb);
            return () => this.frameListeners.delete(cb);
          },
        }
      : null;
    const tracks: MediaStreamTrack[] = [];
    if (options.audio) {
      this.audioCtx = new AudioContext({ sampleRate: 48000 });
      const destination = this.audioCtx.createMediaStreamDestination();
      this.audioSink = destination;
      tracks.push(...destination.stream.getTracks());
      if (typeof document !== "undefined" && this.audioCtx.state === "suspended") {
        this.audioGestureAttached = true;
        document.addEventListener("pointerdown", this.onAudioGesture, {
          capture: true,
          passive: true,
        });
        document.addEventListener("keydown", this.onAudioGesture, {
          capture: true,
          passive: true,
        });
      }
    }
    this.stream = new MediaStream(tracks);
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", this.onVisibilityChange);
    }
    worker.onmessage = (event: MessageEvent<WorkerOutMessage>) =>
      this.handleWorkerMessage(event.data);
    worker.onerror = event => this.onSocketError(event.message || "media worker failed");
    if (options.video) {
      this.lastKeyframeReqMs = performance.now();
      this.send({
        case: "subscribe",
        value: {
          video: true,
          // Audio subscribes on its own /api/rt socket inside the worker.
          audio: false,
          // Settings are shared; advertise only decode capability.
          videoCodecs: capability.codecs,
          supportsIntraRefresh: true, // WebCodecs handles GDR
          supportsChroma444: this.canUseChroma444(),
        },
      });
    }
  }

  private audioSink: MediaStreamAudioDestinationNode | null = null;

  stats(): Record<string, string | number> {
    return {
      codec: this.info ? VideoCodec[this.info.codec] : "-",
      fps: this.info ? `${this.info.fpsNum}/${this.info.fpsDen}` : "-",
      videoFrames: this.counters.videoFrames,
      audioPackets: this.counters.audioPackets,
      /** Frames the server withheld because this link is congested. */
      droppedByServer: this.counters.dropped.toString(),
      captureGaps: this.counters.captureGaps,
      decodeErrors: this.counters.decodeErrors,
      decodeOverflows: this.counters.decodeOverflows,
      decodeQueue: this.decoder?.decodeQueueSize ?? 0,
      inFlightDecodes: this.decodeStartMs.size,
      ipcLagMs: Math.round(this.ipcLagMs * 10) / 10,
      jitterMs: Math.round(this.jitterMs * 10) / 10,
      decodeDelayMs: Math.round(this.decodeDelayMs * 10) / 10,
      chroma444: this.chroma444Disabled
        ? `disabled (${this.chroma444DisabledReason ?? "renderer failure"})`
        : this.capability.chroma444 && this.glSink
          ? `${this.glSink.isActive ? "on" : "off"} (${this.glSink.counters.frames} frames, ${this.glSink.counters.dropped} dropped, ${this.glSink.counters.renderMs.toFixed(1)} ms)${this.chroma444Lagging ? `, lagging: ${this.lagReason}` : ""}`
          : "unsupported",
    };
  }

  stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    if (typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", this.onVisibilityChange);
    }
    this.removeAudioGestureListeners();
    this.worker.onmessage = this.worker.onerror = null;
    this.worker.postMessage({ type: "close" } satisfies WorkerInMessage);
    this.worker.terminate();
    this.dropPendingFrame();
    this.setChroma444Active(false);
    this.setChroma444Lagging(false);
    this.setCanvasActive(false);
    this.nextFrameCallbacks.clear();
    this.decoder?.close();
    this.glSink?.close();
    this.glSink = null;
    this.audioDecoder?.close();
    void this.audioCtx?.close();
    this.stream.getTracks().forEach(t => t.stop());
  }

  private removeAudioGestureListeners(): void {
    if (!this.audioGestureAttached || typeof document === "undefined") return;
    this.audioGestureAttached = false;
    document.removeEventListener("pointerdown", this.onAudioGesture, { capture: true });
    document.removeEventListener("keydown", this.onAudioGesture, { capture: true });
  }

  private handleAudioGesture(): void {
    if (this.stopped || !this.audioCtx) {
      this.removeAudioGestureListeners();
      return;
    }
    if (this.audioCtx.state === "running") {
      this.removeAudioGestureListeners();
      return;
    }
    if (this.audioCtx.state === "suspended") {
      void this.audioCtx
        .resume()
        .then(() => {
          if (this.audioCtx?.state === "running") this.removeAudioGestureListeners();
        })
        .catch(() => undefined);
    }
  }

  private isTabVisible(): boolean {
    return typeof document === "undefined" || document.visibilityState !== "hidden";
  }

  private handleVisibilityChange(): void {
    if (this.stopped) return;
    if (!this.isTabVisible()) {
      // Keep video decoding running while hidden so switching back is instant;
      // only skip 4:4:4 reconstruction and pause 4:4:4 throttling checks.
      this.resetChroma444Eval();
      this.glSink?.dropPending();
    } else {
      this.resetChroma444Eval();
      this.hasDecodeDelay = false;
      this.decodeDelayMs = 0;
      if (this.info?.chroma444) {
        this.chroma444StartedMs = performance.now();
        if (this.pendingFrame && this.canUseChroma444() && this.glSink && this.canvasMounted) {
          const frame = this.pendingFrame;
          this.pendingFrame = null;
          this.glSink.push(frame);
          this.notifyNextFrame();
        }
      }
    }
  }

  private canUseChroma444(): boolean {
    return (
      this.options.video &&
      this.capability.chroma444 &&
      this.glSink !== null &&
      !this.glSink.stopped
    );
  }

  private setCanvasActive(active: boolean): void {
    if (this.canvasActive === active) return;
    this.canvasActive = active;
    this.onCanvasActive?.(active);
  }

  private setChroma444Active(active: boolean): void {
    if (this.chroma444Active === active) return;
    this.chroma444Active = active;
    this.onChroma444Active?.(active);
  }

  private setChroma444Lagging(lagging: boolean): void {
    if (this.chroma444Lagging === lagging) return;
    this.chroma444Lagging = lagging;
    this.onChroma444Lagging?.(lagging);
  }

  /** Forget the lag verdict: 4:4:4 went off, or the video mode changed. */
  private clearChroma444Lag(): void {
    this.lagBadWindows = 0;
    this.lagGoodWindows = 0;
    this.lagReason = null;
    this.setChroma444Lagging(false);
    this.resetChroma444Eval();
  }

  /** Replace the WebGL2 canvas with a fresh 2D canvas if GPU VideoFrame upload fails. */
  private fallbackTo2dCanvas(): void {
    const oldCanvas = this.canvas;
    this.glSink?.close();
    this.glSink = null;
    this.setChroma444Active(false);
    const nextCanvas = document.createElement("canvas");
    nextCanvas.className = "h-full w-full object-contain";
    this.canvas = nextCanvas;
    this.ctx = nextCanvas.getContext("2d", { alpha: false });
    if (this.canvasMounted && this.canvasHost) {
      oldCanvas.remove();
      this.canvasHost.appendChild(nextCanvas);
    }
    // 4:4:4 needs WebGL2: stop the server sending the double-width carrier.
    this.disableChroma444("WebGL2 unavailable");
  }

  private dropPendingFrame(): void {
    if (this.rafId !== null) {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
    if (this.pendingFrame !== null) {
      this.pendingFrame.close();
      this.pendingFrame = null;
    }
  }

  private notifyNextFrame(): void {
    if (this.nextFrameCallbacks.size === 0) return;
    const cbs = [...this.nextFrameCallbacks];
    this.nextFrameCallbacks.clear();
    for (const cb of cbs) cb();
  }

  private queueCanvasFrame(frame: VideoFrame): void {
    if (this.stopped || !this.canvasMounted) {
      frame.close();
      return;
    }
    this.pendingFrame?.close();
    this.pendingFrame = frame;
    if (this.rafId === null) {
      this.rafId = requestAnimationFrame(() => this.flushPendingFrame());
    }
  }

  private flushPendingFrame(): void {
    this.rafId = null;
    const frame = this.pendingFrame;
    this.pendingFrame = null;
    if (!frame) return;
    try {
      if (this.stopped || !this.canvasMounted) return;
      const is444 = this.info?.chroma444 === true;
      if (this.glSink) {
        if (this.glSink.isContextLost) {
          const now = performance.now();
          this.contextLostSinceMs ??= now;
          if (now - this.contextLostSinceMs < CONTEXT_LOST_FALLBACK_MS) return;
          this.contextLostSinceMs = null;
          this.fallbackTo2dCanvas();
        } else {
          this.contextLostSinceMs = null;
          if (this.glSink.present420(frame, is444)) {
            this.setCanvasActive(true);
            this.notifyNextFrame();
            return;
          }
          if (this.glSink.isContextLost) {
            this.contextLostSinceMs ??= performance.now();
            return;
          }
          this.fallbackTo2dCanvas();
        }
      }
      if (this.ctx) {
        const rect = frame.visibleRect;
        const srcW = rect?.width ?? frame.displayWidth;
        const srcH = rect?.height ?? frame.displayHeight;
        const width = is444 ? Math.floor(srcW / 2) : srcW;
        if (this.canvas.width !== width || this.canvas.height !== srcH) {
          this.canvas.width = width;
          this.canvas.height = srcH;
        }
        if (is444) {
          this.ctx.drawImage(frame, 0, 0, width, srcH, 0, 0, width, srcH);
        } else {
          this.ctx.drawImage(frame, 0, 0, width, srcH);
        }
        this.setCanvasActive(true);
        this.notifyNextFrame();
      }
    } finally {
      frame.close();
    }
  }

  private send(msg: MessageInitShape<typeof RtClientMessageSchema>["msg"]): void {
    if (this.stopped) return;
    const message = create(RtClientMessageSchema, { msg });
    const encoded = toBinary(RtClientMessageSchema, message);
    const buffer = encoded.buffer.slice(
      encoded.byteOffset,
      encoded.byteOffset + encoded.byteLength,
    );
    this.worker.postMessage({ type: "send", buffer } satisfies WorkerInMessage, [buffer]);
  }

  private handleWorkerMessage(msg: WorkerOutMessage): void {
    if (this.stopped) return;
    switch (msg.type) {
      case "streamInfo":
        this.handleStreamInfo(msg.info);
        break;
      case "video":
        this.handleVideo(msg.frame);
        break;
      case "audio":
        this.handleAudio(msg.frame);
        break;
      case "close":
        this.onSocketClose(msg.code, msg.reason);
        break;
      case "error":
        this.onSocketError(msg.message);
        break;
    }
  }

  private handleStreamInfo(info: TransferredStreamInfo): void {
    if (this.chroma444Disabled && info.chroma444) return;
    const layoutChanged = this.info !== null && this.info.chroma444 !== info.chroma444;
    this.info = info;
    if (info.chroma444) {
      this.chroma444StartedMs ??= performance.now();
    } else {
      this.chroma444StartedMs = null;
      this.clearChroma444Lag();
    }
    if (layoutChanged || (this.configuredCodec !== null && this.configuredCodec !== info.codec)) {
      // Codec switch: tear the decoder down; the next keyframe restarts it.
      this.decoder?.close();
      this.decoder = null;
      this.decodeStartMs.clear();
      this.awaitingKeyframe = true;
    }
    // Drop any queued rAF or hidden frame on layout change or before 4:4:4 draws.
    if (layoutChanged || (info.chroma444 && this.canUseChroma444())) {
      this.dropPendingFrame();
    }
    this.glSink?.setEnabled(info.chroma444 && this.capability.chroma444);
  }

  private requestKeyframeThrottled(now: number): void {
    if (now - this.lastKeyframeReqMs < this.keyframeBackoffMs) return;
    this.lastKeyframeReqMs = now;
    this.keyframeBackoffMs = Math.min(this.keyframeBackoffMs * 2, KEYFRAME_REQUEST_MAX_MS);
    this.send({ case: "requestKeyframe", value: {} });
  }

  private handleVideo(frame: TransferredVideoFrame): void {
    if (!this.capability.codecs.includes(frame.codec)) return;
    if (this.chroma444Disabled && this.info?.chroma444) return;
    const data = new Uint8Array(frame.buffer, frame.byteOffset, frame.byteLength);
    const recvMs = performance.now();
    const ipcLag = Math.max(0, Date.now() - frame.workerRecvMs);
    this.ipcLagMs = this.ipcLagMs ? this.ipcLagMs + (ipcLag - this.ipcLagMs) / 8 : ipcLag;
    if (ipcLag > MAX_DECODE_LAG_MS) {
      // Main thread / postMessage queue fell behind the worker: drain stale
      // frames cheaply and resync on a fresh keyframe.
      if (this.decoder) {
        this.counters.decodeOverflows++;
        this.decoder.close();
        this.decoder = null;
        this.configuredCodecString = null;
        this.decodeStartMs.clear();
        this.awaitingKeyframe = true;
      }
      this.requestKeyframeThrottled(recvMs);
      this.evaluateChroma444Outcome(recvMs);
      return;
    }
    const tsMs = Number(frame.tsUs) / 1000;
    if (this.lastVideoRecvMs !== null && this.lastVideoTsMs !== null) {
      const transitDiff = Math.abs(recvMs - this.lastVideoRecvMs - (tsMs - this.lastVideoTsMs));
      if (transitDiff < 5000) {
        this.jitterMs += (transitDiff - this.jitterMs) / 16;
      }
    }
    this.lastVideoRecvMs = recvMs;
    this.lastVideoTsMs = tsMs;

    if (frame.dropped > this.counters.dropped) {
      this.counters.dropped = frame.dropped;
    }
    if (this.lastCaptureSeq >= 0n && frame.captureSeq > this.lastCaptureSeq + 1n) {
      this.counters.captureGaps++;
    }
    this.lastCaptureSeq = frame.captureSeq;

    const codec = frame.codec as VideoCodec;
    // Track in-flight chunks via decodeStartMs (submitted - emitted), not only
    // decoder.decodeQueueSize: Firefox decrements decodeQueueSize on IPC send
    // to the GPU process before output() fires, hiding deep decoder backlogs.
    const inFlight = Math.max(this.decoder?.decodeQueueSize ?? 0, this.decodeStartMs.size);
    const oldestPending = this.decodeStartMs.values().next().value;
    const overloaded =
      this.decoder !== null &&
      (inFlight >= MAX_DECODE_QUEUE ||
        (inFlight >= 4 &&
          oldestPending !== undefined &&
          recvMs - oldestPending > MAX_DECODE_LAG_MS));
    if (frame.keyframe) {
      const parsed = parseKeyFrameConfig(codec, data);
      const nextCodecString =
        parsed?.codecString ?? CODEC_STRINGS[codec] ?? CODEC_STRINGS[VideoCodec.H264];
      const nextKey = `${nextCodecString}:${parsed?.width ?? 0}x${parsed?.height ?? 0}`;
      if (nextKey !== this.lagEvalKey) {
        // Another codec or resolution: the old verdict says nothing about it.
        this.lagEvalKey = nextKey;
        this.clearChroma444Lag();
      }
      if (
        !this.decoder ||
        overloaded ||
        this.configuredCodec !== codec ||
        this.configuredCodecString !== nextKey
      ) {
        this.decoder?.close();
        this.decoder = null;
        this.configuredCodecString = null;
        this.decodeStartMs.clear();
        try {
          this.decoder = this.createDecoder(codec, nextCodecString, parsed?.width, parsed?.height);
          this.configuredCodecString = nextKey;
        } catch (e) {
          console.warn("video decoder configure failed", e);
          this.counters.decodeErrors++;
          this.awaitingKeyframe = true;
          this.requestKeyframeThrottled(recvMs);
          return;
        }
      }
      this.awaitingKeyframe = false;
      this.keyframeBackoffMs = KEYFRAME_REQUEST_MIN_MS;
    } else if (!this.decoder || this.awaitingKeyframe) {
      // Infinite-GOP / GDR streams only send IDRs on request: retry after cooldown
      // so a dropped, overloaded, or GPU-reset IDR cannot wedge video permanently.
      // Not counted by the 4:4:4 health check: waiting for an IDR is no lag.
      this.requestKeyframeThrottled(recvMs);
      return; // undecodable until an IDR arrives
    } else if (overloaded) {
      this.counters.decodeOverflows++;
      this.decoder.close();
      this.decoder = null;
      this.configuredCodecString = null;
      this.decodeStartMs.clear();
      this.awaitingKeyframe = true;
      this.requestKeyframeThrottled(recvMs);
      this.evaluateChroma444Outcome(recvMs);
      return;
    }
    const tsUs = Number(frame.tsUs);
    this.decodeStartMs.set(tsUs, recvMs);
    try {
      this.decoder.decode(
        new EncodedVideoChunk({
          type: frame.keyframe ? "key" : "delta",
          timestamp: tsUs,
          data,
        }),
      );
    } catch (e) {
      console.warn("video decode submit failed", e);
      this.counters.decodeErrors++;
      try {
        this.decoder?.close();
      } catch {
        // Already closed by an async error callback.
      }
      this.decoder = null;
      this.configuredCodecString = null;
      this.decodeStartMs.clear();
      this.awaitingKeyframe = true;
      this.requestKeyframeThrottled(recvMs);
      this.evaluateChroma444Outcome(recvMs);
      return;
    }
    this.counters.videoFrames++;
    this.evaluateChroma444Outcome(recvMs);
  }

  private resetChroma444Eval(): void {
    this.evalWindowStartMs = null;
    this.evalWindowReceived = 0;
    this.evalWindowPresentedStart = this.glSink?.counters.frames ?? 0;
    this.evalWindowOverflowsStart = this.counters.decodeOverflows;
  }

  /** Single outcome-oriented check: over each 1 s window (after 1 s warmup),
   * the window is bad if decoded frames lag >100 ms, >35% of the decodable
   * frames fail to present, or the decoder overflowed. Consecutive bad
   * windows raise the lag hint; nothing is changed on the user's behalf. */
  private evaluateChroma444Outcome(now: number): void {
    if (!this.isTabVisible()) return;
    if (this.chroma444Disabled || this.info?.chroma444 !== true || !this.glSink) return;
    if (this.chroma444StartedMs === null || now - this.chroma444StartedMs < CHROMA444_WARMUP_MS) {
      return;
    }
    if (this.evalWindowStartMs === null) {
      this.resetChroma444Eval();
      this.evalWindowStartMs = now;
      this.evalWindowReceived = 1;
      return;
    }
    this.evalWindowReceived++;
    if (now - this.evalWindowStartMs < CHROMA444_EVAL_WINDOW_MS) return;

    const received = this.evalWindowReceived;
    const presented = Math.max(0, this.glSink.counters.frames - this.evalWindowPresentedStart);
    const overflows = this.counters.decodeOverflows - this.evalWindowOverflowsStart;
    this.resetChroma444Eval();
    if (received < CHROMA444_MIN_EVAL_FRAMES) return;

    const dropRatio = 1 - presented / received;
    const lagging = this.hasDecodeDelay && this.decodeDelayMs > CHROMA444_MAX_LAG_MS;
    const reason = lagging
      ? `decode lag ${Math.round(this.decodeDelayMs)} ms`
      : dropRatio > CHROMA444_MAX_DROP_RATIO
        ? `dropped ${Math.round(dropRatio * 100)}% of frames`
        : overflows > 0
          ? "decoder overflow"
          : null;
    if (reason) {
      this.lagGoodWindows = 0;
      this.lagReason = reason;
      if (++this.lagBadWindows >= CHROMA444_LAG_BAD_WINDOWS) this.setChroma444Lagging(true);
    } else {
      this.lagBadWindows = 0;
      if (++this.lagGoodWindows >= CHROMA444_LAG_GOOD_WINDOWS) this.setChroma444Lagging(false);
    }
  }

  private resubscribeVideo(supportsChroma444: boolean): void {
    this.decoder?.close();
    this.decoder = null;
    this.configuredCodecString = null;
    this.decodeStartMs.clear();
    this.hasDecodeDelay = false;
    this.decodeDelayMs = 0;
    this.awaitingKeyframe = true;
    // realtime.rs only re-reads capability on a video false -> true transition;
    // audio runs on its own /api/rt socket and continues uninterrupted.
    this.lastKeyframeReqMs = performance.now();
    this.keyframeBackoffMs = KEYFRAME_REQUEST_MIN_MS;
    this.send({ case: "subscribe", value: { video: false, audio: false } });
    this.send({
      case: "subscribe",
      value: {
        video: true,
        audio: false,
        videoCodecs: this.capability.codecs,
        supportsIntraRefresh: true,
        supportsChroma444,
      },
    });
  }

  /** 4:4:4 cannot be rendered here (renderer failure): tell the server, for
   * the rest of this session, so it stops sending the double-width carrier.
   * Not a performance decision; that one is left to the user. */
  private disableChroma444(reason: string): void {
    if (this.chroma444Disabled || !this.capability.chroma444) return;
    this.chroma444Disabled = true;
    this.chroma444DisabledReason = reason;
    this.chroma444StartedMs = null;
    this.clearChroma444Lag();
    this.dropPendingFrame();
    console.warn(`Chroma444 disabled for this session: ${reason}`);
    this.glSink?.setEnabled(false);
    this.resubscribeVideo(false);
  }

  private createDecoder(
    codec: VideoCodec,
    codecString: string,
    codedWidth?: number,
    codedHeight?: number,
  ): VideoDecoder {
    const decoder = new VideoDecoder({
      output: frame => {
        const startMs = this.decodeStartMs.get(frame.timestamp);
        // Prune any older entries (no B-frames -> monotonic timestamps) so a
        // decoder-dropped chunk cannot permanently inflate decodeStartMs.size.
        for (const ts of this.decodeStartMs.keys()) {
          if (ts > frame.timestamp) break;
          this.decodeStartMs.delete(ts);
        }
        if (startMs !== undefined) {
          const delay = Math.max(0, performance.now() - startMs);
          this.decodeDelayMs = this.hasDecodeDelay
            ? this.decodeDelayMs + (delay - this.decodeDelayMs) / 8
            : delay;
          this.hasDecodeDelay = true;
        }
        const is444 = this.info?.chroma444 === true;
        for (const listener of this.frameListeners.size ? [...this.frameListeners] : []) {
          try {
            listener(frame, is444);
          } catch (e) {
            console.warn("video frame listener failed", e);
          }
        }
        if (this.canUseChroma444() && is444 && this.glSink) {
          if (!this.isTabVisible()) {
            if (this.stopped || !this.canvasMounted) {
              frame.close();
            } else {
              this.pendingFrame?.close();
              this.pendingFrame = frame;
            }
          } else {
            this.dropPendingFrame();
            this.glSink.push(frame);
            this.notifyNextFrame();
          }
        } else {
          this.queueCanvasFrame(frame);
        }
      },
      error: e => {
        if (this.decoder !== decoder) return;
        console.warn("video decode error", e);
        this.counters.decodeErrors++;
        // Recover on the next IDR with a fresh decoder.
        this.decoder = null;
        this.configuredCodecString = null;
        this.decodeStartMs.clear();
        this.awaitingKeyframe = true;
        this.requestKeyframeThrottled(performance.now());
      },
    });
    const config: AnnexBDecoderConfig = {
      codec: codecString,
      ...(codedWidth && codedHeight
        ? {
            codedWidth,
            codedHeight,
            displayAspectWidth: codedWidth,
            displayAspectHeight: codedHeight,
          }
        : {}),
      optimizeForLatency: true,
      ...(codec === VideoCodec.H265
        ? { hevc: { format: "annexb" } }
        : { avc: { format: "annexb" } }),
    };
    try {
      decoder.configure(config);
    } catch (e) {
      decoder.close();
      throw e;
    }
    this.configuredCodec = codec;
    this.configuredCodecString = codecString;
    return decoder;
  }

  private handleAudio(frame: TransferredAudioFrame): void {
    if (!this.audioCtx || !this.audioSink) return;
    // Do not decode or schedule AudioBufferSourceNodes while AudioContext is
    // suspended (autoplay policy before user gesture): currentTime stays at 0
    // and scheduled buffers would accumulate forever (~26 MB/min renderer leak).
    if (this.audioCtx.state !== "running") {
      this.playhead = 0;
      return;
    }
    if (this.audioDecoder && this.audioDecoder.decodeQueueSize >= MAX_AUDIO_DECODE_QUEUE) {
      return;
    }
    const data = new Uint8Array(frame.buffer, frame.byteOffset, frame.byteLength);
    if (!this.audioDecoder) {
      this.audioDecoder = new AudioDecoder({
        output: decoded => this.playAudio(decoded),
        error: e => {
          console.warn("audio decode error", e);
          this.audioDecoder = null; // recreated on the next packet
        },
      });
      this.audioDecoder.configure({ codec: "opus", sampleRate: 48000, numberOfChannels: 2 });
    }
    this.audioDecoder.decode(
      new EncodedAudioChunk({
        type: "key", // every Opus packet is independently decodable
        timestamp: Number(frame.sampleIndex / 48n) * 1000, // µs, only informational
        data,
      }),
    );
    this.counters.audioPackets++;
  }

  /** Schedule one decoded packet at the playhead: gapless while packets
   * keep arriving, skipping ahead (server-side drops) resets latency. */
  private playAudio(data: AudioData): void {
    try {
      const ctx = this.audioCtx;
      if (!ctx || !this.audioSink || ctx.state !== "running") return;
      const now = ctx.currentTime;
      if (this.playhead > now + MAX_AUDIO_LEAD_SECS) return;
      const buffer = ctx.createBuffer(data.numberOfChannels, data.numberOfFrames, data.sampleRate);
      for (let ch = 0; ch < data.numberOfChannels; ch++) {
        const dest = buffer.getChannelData(ch);
        data.copyTo(dest, { planeIndex: ch, format: "f32-planar" });
      }
      const source = ctx.createBufferSource();
      source.buffer = buffer;
      source.connect(this.audioSink);
      source.onended = () => source.disconnect();
      // 30 ms of slack absorbs delivery jitter before it becomes a gap.
      this.playhead = Math.max(this.playhead, now + 0.03);
      source.start(this.playhead);
      this.playhead += buffer.duration;
    } finally {
      data.close();
    }
  }
}
