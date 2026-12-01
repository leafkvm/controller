// Browser decode capabilities, independent of the shared encoder settings.
import { VideoCodec } from "./gen/video_pb";
import { chroma444Supported } from "./chroma444";
import type { TransportKind } from "./transport";

export const CODEC_STRINGS: Record<VideoCodec, string> = {
  [VideoCodec.H264]: "avc1.64002A", // High @ L4.2
  [VideoCodec.H265]: "hev1.1.6.L120.B0", // Main @ L4.0, matches the encoder
};

const RTP_MIME: Record<VideoCodec, string> = {
  [VideoCodec.H264]: "video/h264",
  [VideoCodec.H265]: "video/h265",
};

export const ALL_CODECS: readonly VideoCodec[] = [VideoCodec.H265, VideoCodec.H264];

export const CODEC_LABELS: Record<VideoCodec, string> = {
  [VideoCodec.H264]: "H.264",
  [VideoCodec.H265]: "H.265",
};

export interface Capability {
  codecs: VideoCodec[];
  chroma444: boolean;
}

/** What this browser decodes over `transport`: the RTP receiver's codec
 * list for WebRTC, WebCodecs with the exact stream strings for the
 * realtime plane. Cached per transport: the answer cannot change during
 * the page's lifetime, and probing is not free (a WebGL2 context, async
 * isConfigSupported calls) while it runs on every media (re)connect and
 * every Encoding page mount. */
export function detectCapability(transport: TransportKind): Promise<Capability> {
  let cached = capabilityCache.get(transport);
  if (!cached) {
    cached = probeCapability(transport);
    capabilityCache.set(transport, cached);
  }
  return cached;
}

const capabilityCache = new Map<TransportKind, Promise<Capability>>();

async function probeCapability(transport: TransportKind): Promise<Capability> {
  let codecs: VideoCodec[];
  if (transport === "webrtc") {
    const offered = new Set(
      (RTCRtpReceiver.getCapabilities?.("video")?.codecs ?? []).map(c => c.mimeType.toLowerCase()),
    );
    codecs = ALL_CODECS.filter(c => offered.has(RTP_MIME[c]));
  } else if (typeof VideoDecoder === "undefined") {
    codecs = [];
  } else {
    const supported = await Promise.all(
      ALL_CODECS.map(codec =>
        VideoDecoder.isConfigSupported({ codec: CODEC_STRINGS[codec] }).then(
          r => r.supported === true,
          () => false,
        ),
      ),
    );
    codecs = ALL_CODECS.filter((_, i) => supported[i]);
  }
  return { codecs, chroma444: chroma444Supported(transport) };
}
