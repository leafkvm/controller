import { useCallback } from "react";

import { effectiveScrollMode, wheelReport } from "@/lib/wheel";

import { sendInput } from "./useKvmClient";
import {
  clampRelativeMouseSensitivity,
  useMouseStore,
  useSettingsStore,
  useVideoStore,
} from "./stores";

const calcDelta = (pos: number) => (Math.abs(pos) < 10 ? pos * 2 : pos);
const clampRelativeDelta = (value: number) => Math.max(-128, Math.min(127, Math.round(value)));

// Helper to check if the event is from a touch device
const isTouchPointerEvent = (e: React.PointerEvent) =>
  e.pointerType === "touch" || e.pointerType === "pen";

export default function useMouse() {
  // states
  const { setMouseMove } = useMouseStore();

  const { mouseMode, scrollMode, scrollSensitivity, relativeMouseSensitivity } = useSettingsStore();

  // Mouse reports are fire-and-forget `ClientMessage.input` frames on the
  // dedicated HID pipe; the old rpcHidReady / JSON-RPC fork is gone (both
  // branches mapped to the same arm anyway).
  const reportAbsMouseEvent = useCallback((x: number, y: number, buttons: number) => {
    sendInput({ case: "absMouse", value: { x, y, buttons } });
  }, []);

  const reportRelMouseEvent = useCallback((dx: number, dy: number, buttons: number) => {
    sendInput({ case: "relMouse", value: { dx, dy, buttons } });
  }, []);
  // Mouse-related

  const handleRelMouseMove = useCallback(
    (e: React.PointerEvent) => {
      // Skip touch events - they are handled by useTouchpad
      if (isTouchPointerEvent(e)) return;
      if (mouseMode !== "relative") return;
      // if we ignore the event, double-click will not work
      // if (x === 0 && y === 0 && buttons === 0) return;
      const x = e.movementX;
      const y = e.movementY;
      const buttons = e.buttons;
      const sensitivity = clampRelativeMouseSensitivity(relativeMouseSensitivity);

      const dx = clampRelativeDelta(calcDelta(x) * sensitivity);
      const dy = clampRelativeDelta(calcDelta(y) * sensitivity);
      reportRelMouseEvent(dx, dy, buttons);
      setMouseMove({ x, y, buttons });
    },
    [reportRelMouseEvent, setMouseMove, mouseMode, relativeMouseSensitivity],
  );

  const handleAbsMouseMove = useCallback(
    (e: React.PointerEvent) => {
      // Skip touch events - they are handled by useTouchpad
      if (isTouchPointerEvent(e)) return;

      // Access store directly to keep handler stable and avoid dependency cycles
      const {
        clientWidth: videoClientWidth,
        clientHeight: videoClientHeight,
        width: videoWidth,
        height: videoHeight,
      } = useVideoStore.getState();

      if (!videoClientWidth || !videoClientHeight) return;
      if (mouseMode !== "absolute") return;

      // Get the aspect ratios of the video element and the video stream
      const videoElementAspectRatio = videoClientWidth / videoClientHeight;
      const videoStreamAspectRatio = videoWidth / videoHeight;

      const nativeEvent = e.nativeEvent || e;
      const offsetXValue = nativeEvent.offsetX;
      const offsetYValue = nativeEvent.offsetY;

      // Calculate the effective video display area
      let effectiveWidth = videoClientWidth;
      let effectiveHeight = videoClientHeight;
      let offsetX = 0;
      let offsetY = 0;

      if (videoElementAspectRatio > videoStreamAspectRatio) {
        // Pillarboxing: black bars on the left and right
        effectiveWidth = videoClientHeight * videoStreamAspectRatio;
        offsetX = (videoClientWidth - effectiveWidth) / 2;
      } else if (videoElementAspectRatio < videoStreamAspectRatio) {
        // Letterboxing: black bars on the top and bottom
        effectiveHeight = videoClientWidth / videoStreamAspectRatio;
        offsetY = (videoClientHeight - effectiveHeight) / 2;
      }

      // Clamp mouse position within the effective video boundaries
      const clampedX = Math.min(Math.max(offsetX, offsetXValue), offsetX + effectiveWidth);
      const clampedY = Math.min(Math.max(offsetY, offsetYValue), offsetY + effectiveHeight);

      // Map clamped mouse position to the video stream's coordinate system
      const relativeX = (clampedX - offsetX) / effectiveWidth;
      const relativeY = (clampedY - offsetY) / effectiveHeight;

      // Convert to HID absolute coordinate system (0-32767 range)
      const x = Math.round(relativeX * 32767);
      const y = Math.round(relativeY * 32767);

      // Send mouse movement
      const { buttons } = e;
      reportAbsMouseEvent(x, y, buttons);
    },
    [mouseMode, reportAbsMouseEvent],
  );

  const handleMouseWheel = useCallback(
    (e: WheelEvent | React.WheelEvent) => {
      const mode = effectiveScrollMode(mouseMode, scrollMode);
      const report = wheelReport(e, mode, scrollSensitivity[mode], mouseMode === "relative");
      if (report.wheelX === 0 && report.wheelY === 0) return;
      sendInput({ case: "wheel", value: report });
    },
    [mouseMode, scrollMode, scrollSensitivity],
  );

  const releaseRelativeMouse = useCallback(() => {
    reportRelMouseEvent(0, 0, 0);
  }, [reportRelMouseEvent]);

  const resetMousePosition = useCallback(() => {
    reportAbsMouseEvent(0, 0, 0);
  }, [reportAbsMouseEvent]);

  return {
    handleRelMouseMove,
    handleAbsMouseMove,
    handleMouseWheel,
    releaseRelativeMouse,
    resetMousePosition,
  };
}
