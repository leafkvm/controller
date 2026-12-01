export type ScrollMode = "traditional" | "high-precision";

export const effectiveScrollMode = (mouseMode: string, scrollMode: ScrollMode): ScrollMode =>
  mouseMode === "relative" ? "traditional" : scrollMode;

export const MIN_SCROLL_SENSITIVITY = 0.01;
export const MAX_SCROLL_SENSITIVITY = 100;

export const normalizeScrollSensitivity = (value: number) =>
  Number.isFinite(value)
    ? Math.max(MIN_SCROLL_SENSITIVITY, Math.min(MAX_SCROLL_SENSITIVITY, value))
    : 1;

const clamp = (value: number) => Math.max(-127, Math.min(127, value));

export const scaleScrollNotches = (notches: number, sensitivity: number) =>
  Number.isFinite(notches) ? clamp(notches * normalizeScrollSensitivity(sensitivity)) : 0;

/** Wire units are fractional notches, with HID signs (+Y up, +X right).
 * No device classification: Windows wheel and macOS trackpad pixel deltas
 * share the 100-pixels-per-notch scale in high-precision mode.
 */
export function wheelReport(
  event: Pick<WheelEvent, "deltaMode" | "deltaX" | "deltaY">,
  mode: ScrollMode,
  sensitivity = 1,
  relative = false,
) {
  const highPrecision = !relative && mode === "high-precision";
  // Read the mode before the deltas (some browsers adapt deltas on access).
  const unit = event.deltaMode;
  const divisor = unit === 1 ? 3 : unit === 2 ? 1 : 100;
  const convert = (value: number, direction: number) => {
    if (!Number.isFinite(value)) return 0;
    if (highPrecision) return scaleScrollNotches((direction * value) / divisor, sensitivity);
    // Preserve the original event-based vertical mapping in traditional mode.
    const steps = Math.abs(value) >= 100 ? value / 100 : Math.sign(value);
    return scaleScrollNotches(Math.round(clamp(direction * steps)), sensitivity);
  };
  return {
    wheelX: relative ? 0 : convert(event.deltaX, 1),
    wheelY: convert(event.deltaY, -1),
    highPrecision,
    relative,
  };
}
