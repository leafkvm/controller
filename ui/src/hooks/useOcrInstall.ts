// The OCR models (ocr.proto): installed by download, from Settings > OCR or
// from the prompt text recognition shows when they are missing.

import { create } from "zustand";

import { ErrorCode } from "@/api/gen/common_pb";
import { OcrInstallPhase } from "@/api/gen/ocr_pb";
import { request, type RpcFailure } from "@/hooks/useKvmClient";
import { getProperty } from "@/hooks/useProperty";

/** Why text recognition cannot run: its models are missing, or being
 * installed. */
export type OcrUnavailable = "missing" | "installing";

/** The failures that say so: the install prompt deals with them, not the
 * error toast. */
export const OCR_UNAVAILABLE_CODES: readonly ErrorCode[] = [
  ErrorCode.NOT_INSTALLED,
  ErrorCode.INSTALLING,
];

/** Why a failed text recognition request could not run, if that is why. */
export function unavailableReason(failure: RpcFailure): OcrUnavailable | null {
  if (failure.code === ErrorCode.NOT_INSTALLED) return "missing";
  if (failure.code === ErrorCode.INSTALLING) return "installing";
  return null;
}

/** What the install state already says. A failed install may have left
 * models in place: only the device can tell then. */
export function ocrUnavailableNow(): OcrUnavailable | null {
  const phase = getProperty("ocrInstallState")?.phase;
  if (phase === OcrInstallPhase.NOT_INSTALLED) return "missing";
  if (phase === OcrInstallPhase.DOWNLOADING) return "installing";
  return null;
}

/** The prompt text recognition shows instead of running (OcrInstallPrompt). */
export const useOcrInstallPrompt = create<{ reason: OcrUnavailable | null }>(() => ({
  reason: null,
}));

export function promptOcrInstall(reason: OcrUnavailable | null): void {
  useOcrInstallPrompt.setState({ reason });
}

/** Starts installing the models from `baseUrl`, the URL the files are
 * directly under; empty: the default. Answers at once; the progress is the
 * `ocrInstallState` property. A failure is reported. */
export function startOcrInstall(baseUrl = "") {
  return request({ case: "startOcrInstall", value: { baseUrl } });
}
