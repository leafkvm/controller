// One double-width 4:2:0 carrier, reconstructed with the server's Haar
// layout. Left holds Y/average chroma; right holds horizontal and vertical
// chroma differences. Raw copyTo preserves the packed bytes without RGB conversion.
declare class MediaStreamTrackProcessor {
  constructor(init: { track: MediaStreamTrack; maxBufferSize?: number });
  readonly readable: ReadableStream<VideoFrame>;
}

let webgl2: boolean | undefined;
export function chroma444Supported(transport: "webrtc" | "websocket"): boolean {
  if (typeof VideoFrame === "undefined") return false;
  if (webgl2 === undefined) {
    try {
      webgl2 = !!document.createElement("canvas").getContext("webgl2");
    } catch {
      webgl2 = false;
    }
  }
  if (!webgl2) return false;
  return transport === "websocket"
    ? typeof VideoDecoder !== "undefined"
    : typeof (globalThis as { MediaStreamTrackProcessor?: unknown }).MediaStreamTrackProcessor ===
        "function";
}

interface Planes {
  data: Uint8Array;
  layout: PlaneLayout[];
  planar: boolean;
  width: number;
  height: number;
}

export interface Chroma444SinkOptions {
  /** Passed to canvas.getContext("webgl2"). Defaults to true for WebRTC;
   * WebSocket disables it to avoid Windows D3D11 DirectComposition swapchain
   * glitches in scrolled (1:1) or multi-window layouts. */
  desynchronized?: boolean;
}

/** Owns pushed frames. While copyTo is in flight only the newest waits. */
export class Chroma444Sink {
  readonly canvas = document.createElement("canvas");
  onActiveChange: ((active: boolean) => void) | null = null;
  onContextRestored: (() => void) | null = null;
  /** Reconstruction failed for good (e.g. an unsupported decoded format). */
  onFailed: ((reason: string) => void) | null = null;
  private enabled = false;
  private active = false;
  private failed = false;
  private closed = false;
  private readonly renderer: Renderer | null;
  private busy = false;
  private next: VideoFrame | null = null;
  private buffer: ArrayBuffer | null = null;
  private generation = 0;
  private sourceWidth = 0;
  private sourceHeight = 0;
  readonly counters = { frames: 0, dropped: 0, renderMs: 0 };

  constructor(options?: Chroma444SinkOptions) {
    this.canvas.width = 2;
    this.canvas.height = 2;
    let renderer: Renderer | null = null;
    try {
      renderer = new Renderer(this.canvas, options?.desynchronized ?? true, () =>
        this.onContextRestored?.(),
      );
    } catch (e) {
      console.warn("Chroma444 renderer unavailable", e);
      this.failed = true;
    }
    this.renderer = renderer;
  }

  get isActive(): boolean {
    return this.active;
  }
  get stopped(): boolean {
    return this.failed || this.closed;
  }
  get isContextLost(): boolean {
    return this.renderer?.isContextLost ?? false;
  }

  mount(host: HTMLElement, onActive: (active: boolean) => void): () => void {
    this.canvas.className = "h-full w-full object-contain";
    host.appendChild(this.canvas);
    this.onActiveChange = onActive;
    onActive(this.active);
    return () => {
      this.onActiveChange = null;
      this.canvas.remove();
      onActive(false);
    };
  }

  setEnabled(enabled: boolean): void {
    if (enabled === this.enabled) return;
    this.enabled = enabled;
    this.generation++;
    this.next?.close();
    this.next = null;
    this.setActive(false);
  }

  /** WebRTC mode properties and decoded frames arrive independently. Reject
   * old-size frames during a rebuild rather than reconstructing a 420 image. */
  setSourceSize(width: number, height: number): void {
    if (width === this.sourceWidth && height === this.sourceHeight) return;
    this.sourceWidth = width;
    this.sourceHeight = height;
    this.generation++;
    this.next?.close();
    this.next = null;
    this.setActive(false);
  }

  push(frame: VideoFrame): void {
    if (this.stopped || !this.enabled) return frame.close();
    if (
      this.sourceWidth &&
      (frame.visibleRect?.width !== 2 * this.sourceWidth ||
        frame.visibleRect?.height !== this.sourceHeight)
    )
      return frame.close();
    if (this.busy) {
      if (this.next) {
        this.next.close();
        this.counters.dropped++;
      }
      this.next = frame;
    } else {
      void this.render(frame);
    }
  }

  dropPending(): void {
    this.next?.close();
    this.next = null;
  }

  fail(reason: string): void {
    if (this.failed) return;
    console.warn(`Chroma444 disabled: ${reason}`);
    this.failed = true;
    this.next?.close();
    this.next = null;
    this.setActive(false);
    this.onFailed?.(reason);
  }

  /** Blit a decoded 4:2:0 VideoFrame onto this sink's shared WebGL2 canvas.
   * Returns false if the context is lost, unavailable, or upload fails. */
  present420(frame: VideoFrame, cropHalfWidth: boolean): boolean {
    if (this.closed || !this.renderer || this.renderer.isContextLost) return false;
    try {
      return this.renderer.draw420(frame, cropHalfWidth);
    } catch {
      return false;
    }
  }

  close(): void {
    this.closed = true;
    this.next?.close();
    this.next = null;
    this.setActive(false);
    this.renderer?.dispose();
  }

  private async render(frame: VideoFrame): Promise<void> {
    this.busy = true;
    const generation = this.generation;
    const started = performance.now();
    try {
      const format = frame.format;
      if (format !== "NV12" && format !== "I420")
        throw new Error(`unsupported decoded format ${format}`);
      const size = frame.allocationSize();
      if (!this.buffer || this.buffer.byteLength < size) this.buffer = new ArrayBuffer(size);
      const data = new Uint8Array(this.buffer, 0, size);
      const layout = await frame.copyTo(data);
      const rect = frame.visibleRect!;
      if (!this.stopped && this.enabled && this.renderer && generation === this.generation) {
        this.renderer.draw(
          { data, layout, planar: format === "I420", width: rect.width, height: rect.height },
          frame.colorSpace,
        );
        this.counters.frames++;
        this.counters.renderMs = performance.now() - started;
        this.setActive(true);
      }
    } catch (e) {
      this.fail(e instanceof Error ? e.message : String(e));
    } finally {
      frame.close();
      this.busy = false;
    }
    const next = this.next;
    this.next = null;
    if (next) this.push(next);
  }

  private setActive(active: boolean): void {
    if (active === this.active) return;
    this.active = active;
    this.onActiveChange?.(active);
  }
}

/** Kr, Kb luma coefficients per VideoMatrixCoefficients. */
const MATRICES: Record<string, [number, number]> = {
  bt709: [0.2126, 0.0722],
  bt470bg: [0.299, 0.114],
  smpte170m: [0.299, 0.114],
  "bt2020-ncl": [0.2627, 0.0593],
};

const VERTEX = `#version 300 es
void main() {
  // One triangle covering the viewport.
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}`;

const FRAGMENT = `#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D mY, mU, mV;
uniform int mPlanar;
uniform ivec2 size;
uniform mat3 yuv2rgb;
uniform vec3 offset, scale;
out vec4 color;

// main chroma sample of block b, channel c (0 = U, 1 = V), 0..255
float mainChroma(ivec2 b, int c) {
  if (mPlanar == 1) return 255.0 * (c == 0 ? texelFetch(mU, b, 0).r : texelFetch(mV, b, 0).r);
  vec2 t = texelFetch(mU, b, 0).rg;
  return 255.0 * (c == 0 ? t.r : t.g);
}

// byte k of aux UV row j (NV12 byte order), 0..255
float auxUvByte(int j, int k) {
  ivec2 p = ivec2((size.x + k) >> 1, j);
  bool even = (k & 1) == 0;
  if (mPlanar == 1) return 255.0 * (even ? texelFetch(mU, p, 0).r : texelFetch(mV, p, 0).r);
  vec2 t = texelFetch(mU, p, 0).rg;
  return 255.0 * (even ? t.r : t.g);
}

void main() {
  ivec2 p = ivec2(gl_FragCoord.xy);
  p.y = size.y - 1 - p.y;
  ivec2 b = p >> 1;
  int hw = size.x >> 1;
  float sx = (p.x & 1) == 0 ? 1.0 : -1.0;
  float sy = (p.y & 1) == 0 ? 1.0 : -1.0;
  float y = 255.0 * texelFetch(mY, p, 0).r;
  vec2 c;
  for (int ch = 0; ch < 2; ch++) {
    int k = ch == 0 ? b.x : hw + b.x;
    float hd = 255.0 * texelFetch(mY, ivec2(size.x + k, p.y), 0).r - 128.0;
    float vd = auxUvByte(b.y, k) - 128.0;
    c[ch] = mainChroma(b, ch) + sy * vd + sx * hd;
  }
  vec3 yuv = (vec3(y, clamp(c, 0.0, 255.0)) - offset) * scale;
  color = vec4(clamp(yuv2rgb * yuv, 0.0, 1.0), 1.0);
}`;

const BLIT_VERTEX = `#version 300 es
const vec2 p[3] = vec2[3](vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
out vec2 uv;
void main() {
  vec2 pos = p[gl_VertexID];
  gl_Position = vec4(pos, 0.0, 1.0);
  uv = vec2(pos.x * 0.5 + 0.5, 0.5 - pos.y * 0.5);
}`;

const BLIT_FRAGMENT = `#version 300 es
// highp: a mediump (fp16 on many GPUs) uv has a 1/2048 step near 1.0, coarser
// than one texel at 4K, so neighbouring pixels would sample the same texel.
precision highp float;
uniform sampler2D uTex;
uniform float uScaleX;
in vec2 uv;
out vec4 fragColor;
void main() {
  fragColor = texture(uTex, vec2(uv.x * uScaleX, uv.y));
}`;

function compileProgram(
  gl: WebGL2RenderingContext,
  vertexSource: string,
  fragmentSource: string,
  label: string,
): WebGLProgram {
  const program = gl.createProgram();
  const shaders: WebGLShader[] = [];
  for (const [type, source] of [
    [gl.VERTEX_SHADER, vertexSource],
    [gl.FRAGMENT_SHADER, fragmentSource],
  ] as const) {
    const shader = gl.createShader(type)!;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
      const log = gl.getShaderInfoLog(shader);
      gl.deleteShader(shader);
      for (const s of shaders) gl.deleteShader(s);
      gl.deleteProgram(program);
      throw new Error(`${label} shader: ${log}`);
    }
    gl.attachShader(program, shader);
    shaders.push(shader);
  }
  gl.linkProgram(program);
  for (const s of shaders) gl.deleteShader(s);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    const log = gl.getProgramInfoLog(program);
    gl.deleteProgram(program);
    throw new Error(`${label} program: ${log}`);
  }
  return program;
}

/** The WebGL2 side: plane textures + the recombination shader (plus optional 4:2:0 blit). */
class Renderer {
  private readonly gl: WebGL2RenderingContext;
  private program!: WebGLProgram;
  private uniforms: Record<string, WebGLUniformLocation | null> = {};
  // One decoded frame: Y, U (UV for NV12), V.
  private textures: WebGLTexture[] = [];
  private readonly sizes: string[] = [];
  // Lazily initialized 4:2:0 VideoFrame blit shader on TEXTURE3.
  private blitProgram: WebGLProgram | null = null;
  private blitTexture: WebGLTexture | null = null;
  private blitScaleXLoc: WebGLUniformLocation | null = null;
  private activeProgram: "haar" | "blit" | null = null;
  private contextLost = false;
  private readonly onContextLost = (e: Event) => {
    e.preventDefault();
    this.contextLost = true;
  };
  private readonly onContextRestored = () => {
    try {
      this.initResources();
      this.contextLost = false;
      this.notifyRestored?.();
    } catch (e) {
      this.contextLost = true;
      console.warn("WebGL2 context restore failed", e);
    }
  };

  constructor(
    private readonly canvas: HTMLCanvasElement,
    desynchronized: boolean,
    private readonly notifyRestored?: () => void,
  ) {
    const gl = canvas.getContext("webgl2", {
      alpha: false,
      antialias: false,
      depth: false,
      desynchronized,
      preserveDrawingBuffer: false,
    });
    if (!gl) throw new Error("no WebGL2");
    this.gl = gl;
    canvas.addEventListener("webglcontextlost", this.onContextLost);
    canvas.addEventListener("webglcontextrestored", this.onContextRestored);
    this.initResources();
  }

  get isContextLost(): boolean {
    return this.contextLost || this.gl.isContextLost();
  }

  dispose(): void {
    this.canvas.removeEventListener("webglcontextlost", this.onContextLost);
    this.canvas.removeEventListener("webglcontextrestored", this.onContextRestored);
    if (!this.gl.isContextLost()) {
      this.gl.getExtension("WEBGL_lose_context")?.loseContext();
    }
  }

  private initResources(): void {
    const { gl } = this;
    this.sizes.length = 0;
    this.uniforms = {};
    this.blitProgram = null;
    this.blitTexture = null;
    this.blitScaleXLoc = null;
    const program = compileProgram(gl, VERTEX, FRAGMENT, "Chroma444");
    this.program = program;
    gl.useProgram(program);
    this.activeProgram = "haar";
    for (const name of ["mPlanar", "size", "yuv2rgb", "offset", "scale"]) {
      this.uniforms[name] = gl.getUniformLocation(program, name);
    }
    this.textures = ["mY", "mU", "mV"].map((name, unit) => {
      const texture = gl.createTexture()!;
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.bindTexture(gl.TEXTURE_2D, texture);
      for (const p of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) {
        gl.texParameteri(gl.TEXTURE_2D, p, gl.NEAREST);
      }
      for (const p of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) {
        gl.texParameteri(gl.TEXTURE_2D, p, gl.CLAMP_TO_EDGE);
      }
      gl.uniform1i(gl.getUniformLocation(program, name), unit);
      return texture;
    });
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
  }

  private ensureBlit(): void {
    if (this.blitProgram && this.blitTexture) return;
    const { gl } = this;
    const program = compileProgram(gl, BLIT_VERTEX, BLIT_FRAGMENT, "VideoBlit");
    this.blitProgram = program;
    gl.useProgram(program);
    this.activeProgram = "blit";
    const texture = gl.createTexture()!;
    gl.activeTexture(gl.TEXTURE3);
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.uniform1i(gl.getUniformLocation(program, "uTex"), 3);
    this.blitTexture = texture;
    this.blitScaleXLoc = gl.getUniformLocation(program, "uScaleX");
  }

  draw420(frame: VideoFrame, cropHalfWidth: boolean): boolean {
    if (this.isContextLost) return false;
    const { gl } = this;
    this.ensureBlit();
    const rect = frame.visibleRect;
    const srcW = rect?.width ?? frame.displayWidth;
    const srcH = rect?.height ?? frame.displayHeight;
    const width = cropHalfWidth ? Math.floor(srcW / 2) : srcW;
    if (this.canvas.width !== width || this.canvas.height !== srcH) {
      this.canvas.width = width;
      this.canvas.height = srcH;
    }
    if (this.activeProgram !== "blit") {
      gl.useProgram(this.blitProgram);
      this.activeProgram = "blit";
    }
    gl.activeTexture(gl.TEXTURE3);
    gl.bindTexture(gl.TEXTURE_2D, this.blitTexture);
    // Reset row stride in case a 4:4:4 plane upload set UNPACK_ROW_LENGTH > 0.
    gl.pixelStorei(gl.UNPACK_ROW_LENGTH, 0);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, frame);
    gl.uniform1f(this.blitScaleXLoc, cropHalfWidth ? 0.5 : 1.0);
    gl.viewport(0, 0, width, srcH);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    return true;
  }

  draw(main: Planes, colorSpace: VideoColorSpace): void {
    if (this.isContextLost) return;
    const { gl } = this;
    if (this.activeProgram !== "haar") {
      gl.useProgram(this.program);
      this.activeProgram = "haar";
    }
    const width = main.width / 2;
    const height = main.height;
    if (this.canvas.width !== width || this.canvas.height !== height) {
      this.canvas.width = width;
      this.canvas.height = height;
    }
    this.uploadFrame(0, main);

    const [kr, kb] = MATRICES[colorSpace.matrix ?? "bt709"] ?? MATRICES.bt709;
    const kg = 1 - kr - kb;
    // Column-major: columns multiply Y', Cb, Cr.
    gl.uniformMatrix3fv(this.uniforms.yuv2rgb, false, [
      1,
      1,
      1,
      0,
      (-2 * (1 - kb) * kb) / kg,
      2 * (1 - kb),
      2 * (1 - kr),
      (-2 * (1 - kr) * kr) / kg,
      0,
    ]);
    if (colorSpace.fullRange) {
      gl.uniform3f(this.uniforms.offset, 0, 128, 128);
      gl.uniform3f(this.uniforms.scale, 1 / 255, 1 / 255, 1 / 255);
    } else {
      gl.uniform3f(this.uniforms.offset, 16, 128, 128);
      gl.uniform3f(this.uniforms.scale, 1 / 219, 1 / 224, 1 / 224);
    }
    gl.uniform1i(this.uniforms.mPlanar, main.planar ? 1 : 0);
    gl.uniform2i(this.uniforms.size, width, height);
    gl.viewport(0, 0, width, height);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  /** Upload one frame's planes to texture units base..base+2. */
  private uploadFrame(base: number, f: Planes): void {
    const { gl } = this;
    const cw = f.width >> 1;
    const ch = f.height >> 1;
    this.upload(base, gl.R8, gl.RED, 1, f.width, f.height, f.data, f.layout[0]);
    if (f.planar) {
      this.upload(base + 1, gl.R8, gl.RED, 1, cw, ch, f.data, f.layout[1]);
      this.upload(base + 2, gl.R8, gl.RED, 1, cw, ch, f.data, f.layout[2]);
    } else {
      this.upload(base + 1, gl.RG8, gl.RG, 2, cw, ch, f.data, f.layout[1]);
    }
  }

  private upload(
    unit: number,
    internal: number,
    format: number,
    bytesPerPixel: number,
    width: number,
    height: number,
    data: Uint8Array,
    plane: PlaneLayout,
  ): void {
    const { gl } = this;
    gl.activeTexture(gl.TEXTURE0 + unit);
    gl.bindTexture(gl.TEXTURE_2D, this.textures[unit]);
    const key = `${internal}:${width}x${height}`;
    if (this.sizes[unit] !== key) {
      gl.texImage2D(gl.TEXTURE_2D, 0, internal, width, height, 0, format, gl.UNSIGNED_BYTE, null);
      this.sizes[unit] = key;
    }
    gl.pixelStorei(gl.UNPACK_ROW_LENGTH, plane.stride / bytesPerPixel);
    gl.texSubImage2D(
      gl.TEXTURE_2D,
      0,
      0,
      0,
      width,
      height,
      format,
      gl.UNSIGNED_BYTE,
      data,
      plane.offset,
    );
  }
}

/** WebRTC needs one native decoder and one track reader. No timestamp pairing. */
export function pumpWebRtcTrack(sink: Chroma444Sink, track: MediaStreamTrack): void {
  void (async () => {
    const reader = new MediaStreamTrackProcessor({ track, maxBufferSize: 2 }).readable.getReader();
    try {
      while (!sink.stopped) {
        const { value: frame, done } = await reader.read();
        if (done) return;
        sink.push(frame);
      }
    } catch (e) {
      console.warn("Chroma444 track reader stopped", e);
    } finally {
      await reader.cancel().catch(() => undefined);
      reader.releaseLock();
    }
  })();
}
