// Text recognition (ocr.proto): the picture freezes, the user drags over
// part of it, and the device reads the text there. While it is on, the
// video view sends no keyboard or mouse input to the target (`WebRTCVideo`).
//
// The picture freezes at once on a copy of the frame on screen. The device
// then snapshots the frame current when the request arrives, and names it by
// its id in the stream: the frames shown from the click on are kept (the
// last second of them) to find that one, which is shown when it is. When it
// cannot be (skipped by the encoder, not shown in time, frames that cannot
// be told apart), the snapshot's own JPEG is fetched instead. Regions are
// kept as fractions of the frame, and go out in the snapshot's pixels.
//
// Two modes (a setting): "region" reads a region the user drags over the
// picture; "overlay" reads the whole frame as soon as the snapshot is there,
// and its text is laid over the picture to be selected and copied.

import { create } from "zustand";

import type { OcrLine } from "@/api/gen/ocr_pb";
import { requestValue, type RpcFailure } from "@/hooks/useKvmClient";
import {
  OCR_UNAVAILABLE_CODES,
  ocrUnavailableNow,
  promptOcrInstall,
  unavailableReason,
} from "@/hooks/useOcrInstall";
import { useSettingsStore, type TextRecognitionMode } from "@/hooks/stores";
import { bitmapCanvas, type FrameSource } from "@/lib/videoFrames";

/** A rectangle of the frame, in fractions (0..1) of its width and height. */
export interface FrameRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** What is shown frozen: the frame on screen as the user asked (client),
 * then the snapshot's own frame as the stream showed it (frame), or as the
 * device's JPEG (device). */
export type FrozenPicture =
  | { source: "client" | "frame"; width: number; height: number; canvas: HTMLCanvasElement }
  | { source: "device"; width: number; height: number; url: string };

/** The frame the device keeps and reads from. */
export interface OcrSnapshot {
  id: string;
  width: number;
  height: number;
}

export interface OcrResult {
  lines: OcrLine[];
  /** Of the image the quads are in. */
  width: number;
  height: number;
}

interface TextRecognitionState {
  /** off: the live video; capturing: no picture yet; frozen: a picture is
   * shown and a region can be picked. */
  phase: "off" | "capturing" | "frozen";
  mode: TextRecognitionMode;
  picture: FrozenPicture | null;
  /** Set once the device has answered. */
  snapshot: OcrSnapshot | null;
  /** The region last picked (region mode). */
  region: FrameRect | null;
  /** `region`, or the whole frame (overlay mode), is being read, or waits
   * for the snapshot to be read. */
  busy: boolean;
  /** What was read. */
  result: OcrResult | null;
}

const OFF: TextRecognitionState = {
  phase: "off",
  mode: "region",
  picture: null,
  snapshot: null,
  region: null,
  busy: false,
  result: null,
};

export const useTextRecognition = create<TextRecognitionState>(() => OFF);

let frameSource: FrameSource | null = null;

/** The video view says how to get at the frames it shows; null while it
 * shows none. */
export function setFrameSource(source: FrameSource | null): void {
  frameSource = source;
}

/** Frames kept: those shown within this long, at most this many. */
const KEEP_MS = 1000;
const KEEP_FRAMES = 60;
/** How long after the answer the snapshot's frame may still be shown. */
const WAIT_MS = 500;

interface ShownFrame {
  id: number | null;
  at: number;
  copy: Promise<ImageBitmap | null>;
}

const drop = (frame: ShownFrame) => void frame.copy.then(bitmap => bitmap?.close());

/** The frames shown since the picture froze, kept to find the snapshot's. */
class FrameCache {
  private frames: ShownFrame[] = [];
  private unwatch: (() => void) | null;
  private closed = false;
  private wanted: number | null = null;
  private found: ((frame: ShownFrame | null) => void) | null = null;
  private timer: ReturnType<typeof setTimeout> | undefined;

  constructor(private readonly source: FrameSource | null) {
    this.unwatch =
      source?.watch((id, copy) => this.add({ id, at: performance.now(), copy })) ?? null;
  }

  /** Frames cannot be told apart, or are not watched at all. */
  private get blind(): boolean {
    return !this.unwatch;
  }

  private dropAll(): void {
    this.frames.forEach(drop);
    this.frames = [];
  }

  private add(frame: ShownFrame): void {
    if (this.closed) return drop(frame);
    if (frame.id === null) {
      // This browser does not tell frames apart: stop keeping them.
      drop(frame);
      this.unwatch?.();
      this.unwatch = null;
      this.dropAll();
    } else {
      this.frames.push(frame);
      const now = performance.now();
      while (this.frames.length > KEEP_FRAMES || now - this.frames[0].at > KEEP_MS) {
        drop(this.frames.shift()!);
      }
    }
    this.check();
  }

  /** Once the frame wanted is known: settles the search when it is here,
   * when a newer one is (it was skipped), or when frames cannot be told
   * apart; otherwise lets go of the older frames kept. */
  private check(): void {
    const { wanted, source } = this;
    if (wanted === null || !source || !this.found) return;
    if (this.blind) return this.finish(null);
    const hit = this.frames.find(frame => frame.id === wanted);
    if (hit) {
      this.frames.splice(this.frames.indexOf(hit), 1);
      return this.finish(hit);
    }
    if (this.frames.some(frame => source.isNewer(frame.id!, wanted))) return this.finish(null);
    this.dropAll();
  }

  private finish(frame: ShownFrame | null): void {
    const found = this.found;
    this.found = null;
    this.close();
    found?.(frame);
  }

  /** The copy of the frame `frameId` names, as soon as it is shown; null if
   * it was skipped, is not shown within WAIT_MS, or cannot be told. */
  async find(frameId: bigint): Promise<ImageBitmap | null> {
    if (this.closed || !this.source) return null;
    this.wanted = this.source.idOf(frameId);
    const frame = await new Promise<ShownFrame | null>(resolve => {
      this.found = resolve;
      this.timer = setTimeout(() => this.finish(null), WAIT_MS);
      this.check();
    });
    return frame ? frame.copy : null;
  }

  /** Stops watching and lets go of every frame kept. */
  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.unwatch?.();
    this.unwatch = null;
    clearTimeout(this.timer);
    this.dropAll();
    const found = this.found;
    this.found = null;
    found?.(null);
  }
}

// Bumped by every start and exit, and by every read: an answer to an older
// one is dropped.
let session = 0;
let reads = 0;
let cache: FrameCache | null = null;

/** Back to the live video, at any point. */
export function exitTextRecognition(): void {
  session++;
  cache?.close();
  cache = null;
  const { picture } = useTextRecognition.getState();
  if (picture?.source === "device") URL.revokeObjectURL(picture.url);
  useTextRecognition.setState(OFF);
}

/** Shows `canvas` frozen (TextRecognitionOverlay names it). */
function showCanvas(canvas: HTMLCanvasElement, source: "client" | "frame"): void {
  canvas.className = "block h-full w-full";
  canvas.setAttribute("role", "img");
  canvas.dataset.source = source;
  const { width, height } = canvas;
  useTextRecognition.setState({ phase: "frozen", picture: { source, width, height, canvas } });
}

/** A copy of the frame on screen, or null if none can be made. */
async function copyFrameOnScreen(source: FrameSource | null): Promise<HTMLCanvasElement | null> {
  try {
    return (await source?.grab()) ?? null;
  } catch (error) {
    console.warn("Could not copy the video frame", error);
    return null;
  }
}

/** Back to the live video after a failure. One because the models are
 * missing or being installed is not reported: the install prompt says so. */
function leaveOnFailure(failure: RpcFailure): void {
  exitTextRecognition();
  const reason = unavailableReason(failure);
  if (reason) promptOcrInstall(reason);
}

/** Fetches the snapshot's JPEG and shows it; a failure leaves the live
 * video. */
async function showSnapshotImage(current: number, snapshot: OcrSnapshot): Promise<void> {
  const outcome = await requestValue(
    { case: "ocrSnapshotImage", value: { snapshotId: snapshot.id } },
    "ocrSnapshotImage",
    { handles: OCR_UNAVAILABLE_CODES },
  );
  if (current !== session) return;
  if (!outcome.ok) {
    leaveOnFailure(outcome);
    return;
  }
  const url = URL.createObjectURL(
    new Blob([outcome.value.jpeg.slice() as BufferSource], { type: "image/jpeg" }),
  );
  // Decoded before it is shown, so that it appears whole.
  const image = new Image();
  image.src = url;
  await image.decode().catch(() => undefined);
  if (current !== session) {
    URL.revokeObjectURL(url);
    return;
  }
  const { width, height } = snapshot;
  useTextRecognition.setState({
    phase: "frozen",
    picture: { source: "device", width, height, url },
  });
}

/** Freezes the picture: at once on the frame on screen, then on the
 * snapshot's own frame. A failed snapshot leaves the live video. Models
 * known to be missing or being installed prompt to install them instead. */
export async function startTextRecognition(): Promise<void> {
  if (useTextRecognition.getState().phase !== "off") return;
  const unavailable = ocrUnavailableNow();
  if (unavailable) {
    promptOcrInstall(unavailable);
    return;
  }
  const current = ++session;
  const mode = useSettingsStore.getState().textRecognitionMode;
  // Overlay mode reads the whole frame as soon as the snapshot is there.
  useTextRecognition.setState({ ...OFF, phase: "capturing", mode, busy: mode === "overlay" });
  const source = frameSource;
  const frames = new FrameCache(source);
  cache = frames;
  // Not waiting for the copy (on WebSocket up to the next frame decoded).
  const answer = requestValue({ case: "ocrSnapshot", value: {} }, "ocrSnapshot", {
    handles: OCR_UNAVAILABLE_CODES,
  });
  void copyFrameOnScreen(source).then(canvas => {
    // The snapshot's frame may already be there.
    if (canvas && current === session && !useTextRecognition.getState().picture) {
      showCanvas(canvas, "client");
    }
  });

  const outcome = await answer;
  if (current !== session) return;
  if (!outcome.ok) {
    leaveOnFailure(outcome);
    return;
  }
  const { snapshotId: id, frameId, width, height } = outcome.value;
  const snapshot = { id, width, height };
  useTextRecognition.setState({ snapshot });
  // Reading does not wait for the picture.
  if (useTextRecognition.getState().busy) void readRegion();

  const bitmap = await frames.find(frameId);
  if (current !== session) {
    bitmap?.close();
    return;
  }
  if (bitmap) showCanvas(bitmapCanvas(bitmap), "frame");
  else await showSnapshotImage(current, snapshot);
}

/** `region` in pixels of a `width` x `height` image, out to whole pixels. */
function inPixels(region: FrameRect, width: number, height: number) {
  const x = Math.floor(region.x * width);
  const y = Math.floor(region.y * height);
  return {
    x,
    y,
    width: Math.min(width, Math.ceil((region.x + region.width) * width)) - x,
    height: Math.min(height, Math.ceil((region.y + region.height) * height)) - y,
  };
}

/** Reads the region picked (the whole frame in overlay mode), once there
 * is a snapshot to read it from. */
async function readRegion(): Promise<void> {
  const { snapshot, region, mode } = useTextRecognition.getState();
  if (!snapshot || (mode === "region" && !region)) return;
  const current = session;
  const read = ++reads;
  const outcome = await requestValue(
    {
      case: "ocr",
      value: {
        image: { case: "snapshotId", value: snapshot.id },
        region:
          mode === "region" && region
            ? inPixels(region, snapshot.width, snapshot.height)
            : undefined,
      },
    },
    "ocr",
    { handles: OCR_UNAVAILABLE_CODES },
  );
  if (current !== session || read !== reads) return;
  // Other failures are reported; the picture stays, to try another region.
  if (!outcome.ok && unavailableReason(outcome)) return leaveOnFailure(outcome);
  useTextRecognition.setState({
    busy: false,
    result: outcome.ok
      ? {
          lines: outcome.value.lines,
          width: outcome.value.width || snapshot.width,
          height: outcome.value.height || snapshot.height,
        }
      : null,
  });
}

/** Reads `region` of the snapshot (region mode): now, or as soon as the
 * snapshot is there. A failure is reported. */
export function recognizeRegion(region: FrameRect): void {
  const { picture, mode } = useTextRecognition.getState();
  if (!picture || mode !== "region") return;
  useTextRecognition.setState({ region, busy: true, result: null });
  void readRegion();
}

/** Switches the mode (a setting); a picture frozen now is read anew in it. */
export function setTextRecognitionMode(mode: TextRecognitionMode): void {
  useSettingsStore.getState().setTextRecognitionMode(mode);
  const state = useTextRecognition.getState();
  if (state.phase === "off" || state.mode === mode) return;
  // An answer for the other mode is dropped.
  reads++;
  useTextRecognition.setState({ mode, region: null, result: null, busy: mode === "overlay" });
  void readRegion();
}
