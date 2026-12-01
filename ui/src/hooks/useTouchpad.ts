import { useCallback, useRef, useState } from "react";

import { effectiveScrollMode, scaleScrollNotches } from "@/lib/wheel";

import {
  clampRelativeMouseSensitivity,
  useSettingsStore,
  useVideoStore,
  useMouseStore,
} from "./stores";
import { sendInput } from "./useKvmClient";

// --- Configuration ---
const SENSITIVITY = 1;
const MOVEMENT_THRESHOLD = 5; // Minimum movement to consider as "moved"
const clampRelativeDelta = (value: number) => Math.max(-128, Math.min(127, Math.round(value)));

interface TouchState {
  lastTouchX: number;
  lastTouchY: number;
  sessionMaxTouches: number;
  touchStartTime: number;
  hasMoved: boolean;
  // For 2-finger scroll
  lastAvgY: number;
  // For 3-finger drag
  lastAvgX: number;
  isDragging: boolean;
  isScrolling: boolean;
  // Debounce protection: lock input when a multi-finger gesture ends
  // due to partial finger release, until all fingers are lifted.
  isLocked: boolean;
  lockedFromGesture: "scroll" | "drag" | null;
}

export default function useTouchpad() {
  const { mouseMode, scrollMode, scrollSensitivity, relativeMouseSensitivity } = useSettingsStore();
  // Fire-and-forget `ClientMessage.input` frames; see hooks/useKvmClient.
  const reportAbsMouseEvent = useCallback((x: number, y: number, buttons: number) => {
    sendInput({ case: "absMouse", value: { x, y, buttons } });
  }, []);
  const reportRelMouseEvent = useCallback((dx: number, dy: number, buttons: number) => {
    sendInput({ case: "relMouse", value: { dx, dy, buttons } });
  }, []);

  // Virtual cursor position for touch mode (absolute mode)
  const { virtualCursorX, virtualCursorY, setVirtualCursorPosition } = useMouseStore();

  // Track touch state with refs to avoid re-renders during touch gestures
  const touchStateRef = useRef<TouchState>({
    lastTouchX: 0,
    lastTouchY: 0,
    sessionMaxTouches: 0,
    touchStartTime: 0,
    hasMoved: false,
    lastAvgY: 0,
    lastAvgX: 0,
    isDragging: false,
    isScrolling: false,
    isLocked: false,
    lockedFromGesture: null,
  });

  const [virtualCursorVisible, setVirtualCursorVisible] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  const [isScrolling, setIsScrolling] = useState(false);

  // Initialize virtual cursor to center of video when video dimensions change
  const initializeVirtualCursor = useCallback(() => {
    const { clientWidth, clientHeight } = useVideoStore.getState();
    if (clientWidth && clientHeight && virtualCursorX === 0 && virtualCursorY === 0) {
      // Initialize to center of video in HID coordinates (0-32767)
      setVirtualCursorPosition(16383, 16383);
    }
  }, [virtualCursorX, virtualCursorY, setVirtualCursorPosition]);

  // Convert virtual cursor position to HID coordinates and send
  const sendAbsolutePosition = useCallback(
    (buttons: number) => {
      reportAbsMouseEvent(virtualCursorX, virtualCursorY, buttons);
    },
    [reportAbsMouseEvent, virtualCursorX, virtualCursorY],
  );

  // Move virtual cursor by delta (in screen pixels) and convert to HID coordinates
  // Returns the new HID coordinates for sending to backend
  const moveVirtualCursor = useCallback(
    (dx: number, dy: number, baseX?: number, baseY?: number): { newX: number; newY: number } => {
      const {
        clientWidth,
        clientHeight,
        width: videoWidth,
        height: videoHeight,
      } = useVideoStore.getState();
      if (!clientWidth || !clientHeight) return { newX: virtualCursorX, newY: virtualCursorY };

      // Calculate effective video area (accounting for letterboxing/pillarboxing)
      const videoElementAspectRatio = clientWidth / clientHeight;
      const videoStreamAspectRatio = videoWidth / videoHeight;

      let effectiveWidth = clientWidth;
      let effectiveHeight = clientHeight;

      if (videoElementAspectRatio > videoStreamAspectRatio) {
        effectiveWidth = clientHeight * videoStreamAspectRatio;
      } else if (videoElementAspectRatio < videoStreamAspectRatio) {
        effectiveHeight = clientWidth / videoStreamAspectRatio;
      }

      // Convert pixel delta to HID coordinate delta
      // HID range is 0-32767
      const hidDx = (dx / effectiveWidth) * 32767 * SENSITIVITY;
      const hidDy = (dy / effectiveHeight) * 32767 * SENSITIVITY;

      // Update virtual cursor position, clamping to valid range
      const startX = baseX ?? virtualCursorX;
      const startY = baseY ?? virtualCursorY;

      const newX = Math.max(0, Math.min(32767, startX + hidDx));
      const newY = Math.max(0, Math.min(32767, startY + hidDy));

      setVirtualCursorPosition(Math.round(newX), Math.round(newY));
      return { newX: Math.round(newX), newY: Math.round(newY) };
    },
    [virtualCursorX, virtualCursorY, setVirtualCursorPosition],
  );

  // Handle scroll events
  const handleTouchScroll = useCallback(
    (deltaY: number) => {
      const mode = effectiveScrollMode(mouseMode, scrollMode);
      if (mode === "high-precision") {
        sendInput({
          case: "wheel",
          value: {
            wheelY: scaleScrollNotches(-deltaY / 100, scrollSensitivity[scrollMode]),
            highPrecision: true,
          },
        });
        return;
      }

      // Convert delta to scroll value
      const scrollValue = Math.sign(deltaY) * Math.min(Math.abs(deltaY) * 0.1, 127);
      const clampedScrollValue = Math.max(-127, Math.min(127, scrollValue));
      const invertedScrollValue = -clampedScrollValue;

      sendInput({
        case: "wheel",
        value: {
          wheelY: scaleScrollNotches(Math.round(invertedScrollValue), scrollSensitivity[mode]),
          relative: mouseMode === "relative",
        },
      });
    },
    [mouseMode, scrollMode, scrollSensitivity],
  );

  // Touch Start Handler
  const handleTouchStart = useCallback(
    (e: React.TouchEvent) => {
      const touches = e.touches;
      const state = touchStateRef.current;

      setVirtualCursorVisible(true);

      console.log("[touchpad] touchstart", {
        touches: touches.length,
        sessionMaxTouches: state.sessionMaxTouches,
        x: touches[0]?.clientX,
        y: touches[0]?.clientY,
      });

      state.sessionMaxTouches = Math.max(state.sessionMaxTouches, touches.length);

      // Re-entry from locked state: if fingers go back up to the gesture count, resume
      if (state.isLocked) {
        if (state.lockedFromGesture === "drag" && touches.length === 3) {
          // Re-enter 3-finger drag
          const avgX = (touches[0].clientX + touches[1].clientX + touches[2].clientX) / 3;
          const avgY = (touches[0].clientY + touches[1].clientY + touches[2].clientY) / 3;
          state.lastAvgX = avgX;
          state.lastAvgY = avgY;
          state.isDragging = true;
          state.isLocked = false;
          state.lockedFromGesture = null;
          console.log("[touchpad] re-entering 3-finger drag from locked state");
        } else if (state.lockedFromGesture === "scroll" && touches.length === 2) {
          // Re-enter 2-finger scroll
          const avgY = (touches[0].clientY + touches[1].clientY) / 2;
          state.lastAvgY = avgY;
          state.isScrolling = true;
          state.isLocked = false;
          state.lockedFromGesture = null;
          console.log("[touchpad] re-entering 2-finger scroll from locked state");
        }
        // Otherwise stay locked, ignore new finger additions
        return;
      }

      if (touches.length === 1) {
        // Single finger
        state.isDragging = false;
        state.isScrolling = false;
        setIsDragging(false);
        setIsScrolling(false);
        state.lastTouchX = touches[0].clientX;
        state.lastTouchY = touches[0].clientY;
        state.touchStartTime = Date.now();
        state.hasMoved = false;
      } else if (touches.length === 2) {
        // Two fingers (scroll / right-click)
        const avgY = (touches[0].clientY + touches[1].clientY) / 2;
        state.lastAvgY = avgY;
        state.lastTouchY = avgY;
        state.touchStartTime = Date.now();
        state.hasMoved = false;
        state.isDragging = false;
        state.isScrolling = false;
        setIsDragging(false);
        setIsScrolling(false);
      } else if (touches.length === 3) {
        // Three fingers (drag)
        const avgX = (touches[0].clientX + touches[1].clientX + touches[2].clientX) / 3;
        const avgY = (touches[0].clientY + touches[1].clientY + touches[2].clientY) / 3;
        state.lastAvgX = avgX;
        state.lastAvgY = avgY;
        state.touchStartTime = Date.now();
        state.hasMoved = false;
        state.isDragging = true;
        state.isScrolling = false;
        setIsDragging(true);
        setIsScrolling(false);

        console.log("[touchpad] 3-finger drag start", { avgX, avgY });
      }

      initializeVirtualCursor();
    },
    [initializeVirtualCursor],
  );

  // Touch Move Handler
  const handleTouchMove = useCallback(
    (e: React.TouchEvent) => {
      const touches = e.touches;
      const state = touchStateRef.current;

      setVirtualCursorVisible(true);

      // Debounce protection: ignore all move events while locked
      if (state.isLocked) {
        return;
      }

      state.sessionMaxTouches = Math.max(state.sessionMaxTouches, touches.length);

      // Single finger move
      if (touches.length === 1) {
        const cx = touches[0].clientX;
        const cy = touches[0].clientY;
        const dx = cx - state.lastTouchX;
        const dy = cy - state.lastTouchY;

        setIsDragging(false);
        setIsScrolling(false);

        console.log("[touchpad] move:1", {
          cx,
          cy,
          dx,
          dy,
          hasMoved: state.hasMoved,
        });

        // Movement threshold check
        if (Math.abs(dx) > MOVEMENT_THRESHOLD || Math.abs(dy) > MOVEMENT_THRESHOLD) {
          state.hasMoved = true;
        }

        // Apply movement and send mouse events
        if (mouseMode === "absolute") {
          const { newX, newY } = moveVirtualCursor(dx, dy);
          // Always send mouse position when moving
          const buttons = 0;
          console.log("[touchpad] abs-move", { newX, newY, buttons });
          reportAbsMouseEvent(newX, newY, buttons);
        } else {
          // Relative mode - send relative movement
          const calcDelta = (pos: number) => (Math.abs(pos) < 10 ? pos * 2 : pos);
          const sensitivity = clampRelativeMouseSensitivity(relativeMouseSensitivity);
          const adjustedDx = clampRelativeDelta(calcDelta(dx) * sensitivity);
          const adjustedDy = clampRelativeDelta(calcDelta(dy) * sensitivity);

          const buttons = 0;
          console.log("[touchpad] rel-move", {
            adjustedDx,
            adjustedDy,
            buttons,
          });
          reportRelMouseEvent(adjustedDx, adjustedDy, buttons);
        }

        state.lastTouchX = cx;
        state.lastTouchY = cy;
      }
      // Two finger move (scroll)
      else if (touches.length === 2) {
        const avgY = (touches[0].clientY + touches[1].clientY) / 2;
        const dy = state.lastAvgY - avgY; // Natural scroll direction

        console.log("[touchpad] move:2", {
          avgY,
          dy,
        });

        const scrolling = state.isScrolling || Math.abs(dy) > 2;
        if (scrolling) {
          state.isScrolling = true;
          state.hasMoved = true;
          setIsScrolling(true);
          if (dy !== 0) {
            console.log("[touchpad] scroll", { dy });
            handleTouchScroll(dy);
          }
        }

        state.lastAvgY = avgY;
      }
      // Three finger move (drag)
      else if (touches.length === 3) {
        const avgX = (touches[0].clientX + touches[1].clientX + touches[2].clientX) / 3;
        const avgY = (touches[0].clientY + touches[1].clientY + touches[2].clientY) / 3;
        const dx = avgX - state.lastAvgX;
        const dy = avgY - state.lastAvgY;

        console.log("[touchpad] move:3", {
          avgX,
          avgY,
          dx,
          dy,
          hasMoved: state.hasMoved,
        });

        // Movement threshold check
        if (Math.abs(dx) > MOVEMENT_THRESHOLD || Math.abs(dy) > MOVEMENT_THRESHOLD) {
          state.hasMoved = true;
        }

        // 3-finger drag: move with left button held
        const buttons = 1; // Left button held during drag
        setIsDragging(true);
        setIsScrolling(false);

        if (mouseMode === "absolute") {
          const { newX, newY } = moveVirtualCursor(dx, dy);
          console.log("[touchpad] 3-finger abs-drag", { newX, newY, buttons });
          reportAbsMouseEvent(newX, newY, buttons);
        } else {
          // Relative mode - send relative movement with button held
          const calcDelta = (pos: number) => (Math.abs(pos) < 10 ? pos * 2 : pos);
          const sensitivity = clampRelativeMouseSensitivity(relativeMouseSensitivity);
          const adjustedDx = clampRelativeDelta(calcDelta(dx) * sensitivity);
          const adjustedDy = clampRelativeDelta(calcDelta(dy) * sensitivity);

          console.log("[touchpad] 3-finger rel-drag", {
            adjustedDx,
            adjustedDy,
            buttons,
          });
          reportRelMouseEvent(adjustedDx, adjustedDy, buttons);
        }

        state.lastAvgX = avgX;
        state.lastAvgY = avgY;
      }
    },
    [
      mouseMode,
      moveVirtualCursor,
      reportAbsMouseEvent,
      reportRelMouseEvent,
      relativeMouseSensitivity,
      handleTouchScroll,
    ],
  );

  // Touch End Handler
  const handleTouchEnd = useCallback(
    (e: React.TouchEvent) => {
      const state = touchStateRef.current;

      setVirtualCursorVisible(true);

      console.log("[touchpad] touchend", {
        remainingTouches: e.touches.length,
        sessionMaxTouches: state.sessionMaxTouches,
        hasMoved: state.hasMoved,
        isDragging: state.isDragging,
        isLocked: state.isLocked,
        lockedFromGesture: state.lockedFromGesture,
      });

      // Release drag when fingers lift (even if not all fingers are lifted)
      if (state.isDragging && e.touches.length < 3) {
        console.log("[touchpad] 3-finger drag end - releasing button, locking");
        state.isDragging = false;
        setIsDragging(false);

        // Release the mouse button
        if (mouseMode === "absolute") {
          sendAbsolutePosition(0);
        } else {
          reportRelMouseEvent(0, 0, 0);
        }

        // Lock state machine until all fingers are released (or re-entry)
        if (e.touches.length > 0) {
          state.isLocked = true;
          state.lockedFromGesture = "drag";
        }
      }

      // Lock when scroll gesture loses a finger
      if (state.isScrolling && e.touches.length < 2 && e.touches.length > 0) {
        console.log("[touchpad] 2-finger scroll end - locking");
        state.isScrolling = false;
        setIsScrolling(false);
        state.isLocked = true;
        state.lockedFromGesture = "scroll";
      }

      // Only act when ALL fingers are lifted
      if (e.touches.length === 0) {
        const duration = Date.now() - state.touchStartTime;
        const wasLocked = state.isLocked;

        console.log("[touchpad] gesture-end", {
          duration,
          sessionMaxTouches: state.sessionMaxTouches,
          hasMoved: state.hasMoved,
          wasLocked,
        });

        // Handle clicks (tap without significant movement)
        // Suppress clicks if we were in a locked state (partial finger release from gesture)
        if (!state.hasMoved && !wasLocked) {
          if (state.sessionMaxTouches === 1) {
            console.log("[touchpad] tap-left", { duration });
            // Left click
            if (mouseMode === "absolute") {
              // Click at current virtual cursor position
              sendAbsolutePosition(1);
              setTimeout(() => sendAbsolutePosition(0), 50);
            } else {
              reportRelMouseEvent(0, 0, 1);
              setTimeout(() => reportRelMouseEvent(0, 0, 0), 50);
            }
          } else if (state.sessionMaxTouches === 2) {
            console.log("[touchpad] tap-right", { duration });
            // Right click
            if (mouseMode === "absolute") {
              sendAbsolutePosition(2); // Right button
              setTimeout(() => sendAbsolutePosition(0), 50);
            } else {
              reportRelMouseEvent(0, 0, 2);
              setTimeout(() => reportRelMouseEvent(0, 0, 0), 50);
            }
          }
        }

        // Reset session
        state.sessionMaxTouches = 0;
        state.isScrolling = false;
        state.isDragging = false;
        state.hasMoved = false;
        state.isLocked = false;
        state.lockedFromGesture = null;
        setIsDragging(false);
        setIsScrolling(false);
      }
    },
    [mouseMode, sendAbsolutePosition, reportRelMouseEvent],
  );

  const handlePointerForVirtualCursor = useCallback(
    (e: React.PointerEvent) => {
      if (e.pointerType === "mouse" && virtualCursorVisible) {
        setVirtualCursorVisible(false);
      }
    },
    [virtualCursorVisible],
  );

  // Check if touch interaction is being used
  const isTouchEvent = useCallback((e: React.PointerEvent) => {
    return e.pointerType === "touch" || e.pointerType === "pen";
  }, []);

  return {
    handleTouchStart,
    handleTouchMove,
    handleTouchEnd,
    isTouchEvent,
    handlePointerForVirtualCursor,
    virtualCursorX,
    virtualCursorY,
    virtualCursorVisible,
    isDragging,
    isScrolling,
  };
}
