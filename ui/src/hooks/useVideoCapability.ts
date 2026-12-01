import { useEffect, useState } from "react";

import { EncoderCodec, VideoCodec } from "@/api/gen/video_pb";
import { CODEC_LABELS, detectCapability, type Capability } from "@/api/video-capability";

import { useSettingsStore } from "./stores";
import { useProperty } from "./useProperty";

/** Capability affects negotiation, never the saved shared configuration. */
export function useVideoCapability() {
  const transport = useSettingsStore(state => state.kvmTransport);
  const [detected, setDetected] = useState<{ transport: string; capability: Capability } | null>(
    null,
  );
  useEffect(() => {
    let cancelled = false;
    void detectCapability(transport).then(capability => {
      if (!cancelled) setDetected({ transport, capability });
    });
    return () => {
      cancelled = true;
    };
  }, [transport]);
  const capability = detected?.transport === transport ? detected.capability : null;
  const config = useProperty("encoderConfig");
  const forced =
    config?.codec === EncoderCodec.H265
      ? VideoCodec.H265
      : config?.codec === EncoderCodec.H264
        ? VideoCodec.H264
        : null;
  const incompatibleCodec =
    forced !== null && capability && !capability.codecs.includes(forced)
      ? CODEC_LABELS[forced]
      : null;
  return { capability, incompatibleCodec };
}
