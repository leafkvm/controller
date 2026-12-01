/**
 * Human-readable text for the receiver progress in `video_input_state`. It is
 * chip independent; the bridge log has the details.
 */
import type { TFunction } from "i18next";

import {
  VideoInputFailure,
  VideoInputStage,
  VideoSourceColorSpace,
  VideoSourceEncoding,
  type StreamInfo,
  type VideoInputState,
} from "@/api/gen/video_pb";
import { formatters } from "@/utils";

/** The source's pixel encoding, in HDMI's own terms so not translated. */
export const ENCODING_LABELS: Partial<Record<VideoSourceEncoding, string>> = {
  [VideoSourceEncoding.RGB]: "RGB",
  [VideoSourceEncoding.YUV444]: "YUV 4:4:4",
  [VideoSourceEncoding.YUV422]: "YUV 4:2:2",
  [VideoSourceEncoding.YUV420]: "YUV 4:2:0",
};

export const COLOR_SPACE_LABELS: Partial<Record<VideoSourceColorSpace, string>> = {
  [VideoSourceColorSpace.BT601_525]: "BT.601 (525)",
  [VideoSourceColorSpace.BT601_625]: "BT.601 (625)",
  [VideoSourceColorSpace.BT709]: "BT.709",
  [VideoSourceColorSpace.BT2020_NCL]: "BT.2020",
};

const STAGE_KEYS: Partial<Record<VideoInputStage, string>> = {
  [VideoInputStage.NO_EDID]: "NoEdid",
  [VideoInputStage.NO_SOURCE]: "NoSource",
  [VideoInputStage.CONNECTING]: "Connecting",
  [VideoInputStage.WAIT_CLOCK]: "WaitClock",
  [VideoInputStage.LINK_SETUP]: "LinkSetup",
  [VideoInputStage.WAIT_INFOFRAME]: "WaitInfoframe",
  [VideoInputStage.WAIT_SYNC]: "WaitSync",
  [VideoInputStage.LOCKED]: "Locked",
};

const FAILURE_KEYS: Partial<Record<VideoInputFailure, string>> = {
  [VideoInputFailure.CLOCK_LOST]: "ClockLost",
  [VideoInputFailure.LINK_SETUP]: "LinkSetup",
  [VideoInputFailure.INFOFRAME]: "Infoframe",
  [VideoInputFailure.NO_SYNC]: "NoSync",
  [VideoInputFailure.SYNC_LOST]: "SyncLost",
  [VideoInputFailure.BAD_TIMING]: "BadTiming",
  [VideoInputFailure.FORMAT]: "Format",
};

/** One line for the no-signal overlay. While the receiver retries, its stage
 * changes every few seconds, so the failure that keeps repeating is shown
 * instead. "" when the bridge reports nothing. */
export function inputStatusText(t: TFunction, state: VideoInputState): string {
  const failure = FAILURE_KEYS[state.lastFailure];
  if (state.failureCount > 0 && failure) {
    const reason = t(`VideoDiagnostics.Failure.${failure}`);
    return state.failureCount > 1
      ? t("VideoDiagnostics.FailureRepeated", { reason, count: state.failureCount })
      : reason;
  }
  const stage = STAGE_KEYS[state.stage];
  return stage ? t(`VideoDiagnostics.Stage.${stage}`) : "";
}

/** The stream_info bitrate as shown in the info bar and on the Encoding
 * page: the current target, marked when the adaptive controller sets it. */
export function streamBitrateLabel(t: TFunction, info: StreamInfo): string {
  const bitrate = formatters.kbps(info.bitrateKbps);
  return info.autoBitrate ? t("StreamInfo.AutoBitrate", { bitrate }) : bitrate;
}
