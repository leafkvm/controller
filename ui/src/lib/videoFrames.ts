// The frames the video view shows, for text recognition: a copy of the one on
// screen, to freeze on at once, and copies of those shown next with their ids
// in the stream, to find the device's snapshot among them.

import type { VideoCanvasSink } from "@/api/transport";

/** How text recognition gets at the frames the video view shows. */
export interface FrameSource {
  /** A copy of the frame on screen (or of the next one), or null. */
  grab(): Promise<HTMLCanvasElement | null>;
  /** Calls `onFrame` with each frame shown from now on: its id, null when
   * the browser does not tell it, and a copy (null if none could be made).
   * Returns how to stop; null when frames cannot be watched at all. */
  watch(
    onFrame: (id: number | null, copy: Promise<ImageBitmap | null>) => void,
  ): (() => void) | null;
  /** The id `watch` gives the frame a snapshot names (`frame_id`). */
  idOf(frameId: bigint): number;
  /** Whether frame `a` comes after frame `b`. */
  isNewer(a: number, b: number): boolean;
}

/** Every pixel black: what a WebGL canvas reads back as once its frame has
 * been composited (its drawing buffer is not preserved). A black screen
 * reads so too, and is then not copied. */
function isBlank(ctx: CanvasRenderingContext2D, width: number, height: number): boolean {
  const pixels = new Uint32Array(ctx.getImageData(0, 0, width, height).data.buffer);
  for (const pixel of pixels) {
    // RGBA bytes; little endian puts alpha in the top byte.
    if (pixel & 0x00ffffff) return false;
  }
  return true;
}

/** The `width` x `height` top-left of `source` at its own size, or null if
 * it cannot be read (nothing decoded, a tainted source, blank). */
function copy(source: CanvasImageSource, width: number, height: number): HTMLCanvasElement | null {
  if (!width || !height) return null;
  try {
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    // Read back once, to tell a blank copy; kept in memory, not on the GPU.
    const ctx = canvas.getContext("2d", { alpha: false, willReadFrequently: true });
    if (!ctx) return null;
    ctx.drawImage(source, 0, 0, width, height, 0, 0, width, height);
    return isBlank(ctx, width, height) ? null : canvas;
  } catch (error) {
    console.warn("Could not copy the video frame", error);
    return null;
  }
}

/** A canvas showing `bitmap`, which it takes over. */
export function bitmapCanvas(bitmap: ImageBitmap): HTMLCanvasElement {
  const canvas = document.createElement("canvas");
  canvas.width = bitmap.width;
  canvas.height = bitmap.height;
  const renderer = canvas.getContext("bitmaprenderer");
  if (renderer) {
    renderer.transferFromImageBitmap(bitmap);
  } else {
    canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
    bitmap.close();
  }
  return canvas;
}

/** A copy of a decoded frame (the left half of a Chroma444 carrier). The
 * frame stays the caller's; a clone of it is held only while it is copied. */
function copyVideoFrame(frame: VideoFrame, carrier: boolean): Promise<ImageBitmap | null> {
  const { displayWidth: width, displayHeight: height } = frame;
  const clone = frame.clone();
  return createImageBitmap(clone, 0, 0, carrier ? Math.floor(width / 2) : width, height)
    .catch(() => null)
    .finally(() => clone.close());
}

/** WebRTC: the <video>, also while a Chroma444 canvas covers it; it then
 * plays the double-width carrier (`carrier()`). Frames are told apart by
 * their RTP timestamp, on a 90 kHz clock: (frame_id * 9 / 100) mod 2^32. */
export function videoElementFrames(video: HTMLVideoElement, carrier: () => boolean): FrameSource {
  const width = () => (carrier() ? Math.floor(video.videoWidth / 2) : video.videoWidth);
  return {
    async grab() {
      if (video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) return null;
      return copy(video, width(), video.videoHeight);
    },
    watch(onFrame) {
      if (!("requestVideoFrameCallback" in video)) return null;
      let handle = 0;
      // Runs as each frame is shown, while the <video> holds it.
      const shown: VideoFrameRequestCallback = (_now, metadata) => {
        handle = video.requestVideoFrameCallback(shown);
        const copied = createImageBitmap(video, 0, 0, width(), video.videoHeight).catch(() => null);
        onFrame(metadata.rtpTimestamp ?? null, copied);
      };
      handle = video.requestVideoFrameCallback(shown);
      return () => video.cancelVideoFrameCallback(handle);
    },
    idOf: frameId => Number(((frameId * 9n) / 100n) % 0x1_0000_0000n),
    isNewer(a, b) {
      const ahead = (a - b) >>> 0;
      return ahead !== 0 && ahead < 0x8000_0000;
    },
  };
}

/** WebSocket: decoded onto a canvas (`canvas()`, 2D or WebGL); frames are
 * told apart by their timestamp, which is frame_id itself. */
export function canvasFrames(
  sink: VideoCanvasSink,
  canvas: () => HTMLCanvasElement | null,
): FrameSource {
  return {
    async grab() {
      // A 2D canvas keeps its frame. A WebGL one reads back only while it is
      // drawn, so the next frame decoded is copied instead.
      const shown = canvas();
      const now = shown?.getContext("2d") ? copy(shown, shown.width, shown.height) : null;
      if (now) return now;
      const next = await new Promise<ImageBitmap | null>(resolve => {
        const stop = sink.onFrame((frame, carrier) => {
          stop();
          clearTimeout(timer);
          resolve(copyVideoFrame(frame, carrier));
        });
        const timer = setTimeout(() => {
          stop();
          resolve(null);
        }, 300);
      });
      return next && bitmapCanvas(next);
    },
    watch: onFrame =>
      sink.onFrame((frame, carrier) => onFrame(frame.timestamp, copyVideoFrame(frame, carrier))),
    idOf: frameId => Number(frameId),
    isNewer: (a, b) => a > b,
  };
}
