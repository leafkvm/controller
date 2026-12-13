import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { flushSync } from "react-dom";
import { useResizeObserver } from "usehooks-ts";

import VirtualKeyboard from "@components/VirtualKeyboard";
import Actionbar from "@components/ActionBar";
import MacroBar from "@/components/MacroBar";
import InfoBar from "@components/InfoBar";
import TextRecognitionOverlay from "@components/TextRecognitionOverlay";
import notifications from "@/notifications";
import useKeyboard from "@/hooks/useKeyboard";
import { cx } from "@/tv";
import { keys } from "@/keyboardMappings";
import { useHidStore, useSettingsStore, useUiStore, useVideoStore } from "@/hooks/stores";
import { useKvmAccess, useKvmConnection } from "@/hooks/useKvmClient";
import { usePropertyStore } from "@/hooks/useProperty";
import { StreamState } from "@/api/gen/video_pb";
import { useVideoCapability } from "@/hooks/useVideoCapability";
import useMouse from "@/hooks/useMouse";
import useTouchpad from "@/hooks/useTouchpad";
import { useDevicePixelRatio } from "@/hooks/useDevicePixelRatio";
import {
  exitTextRecognition,
  setFrameSource,
  useTextRecognition,
} from "@/hooks/useTextRecognition";
import { canvasFrames, videoElementFrames } from "@/lib/videoFrames";

import {
  HDMIErrorOverlay,
  NoCommonCodecOverlay,
  LoadingVideoOverlay,
  NoAutoplayPermissionsOverlay,
  PointerLockBar,
} from "./VideoOverlay";

/** e.code, with the two keys some layouts swap put back. */
function getAdjustedKeyCode(e: KeyboardEvent) {
  const key = e.key;
  let code = e.code;

  if (code == "IntlBackslash" && ["`", "~"].includes(key)) {
    code = "Backquote";
  } else if (code == "Backquote" && ["§", "±"].includes(key)) {
    code = "IntlBackslash";
  }
  return code;
}

export default function WebRTCVideo({
  connectionStatusOverlay,
  audioPlaybackAllowed,
}: {
  readonly connectionStatusOverlay?: ReactNode;
  readonly audioPlaybackAllowed: boolean;
}) {
  // Video and stream related refs and states
  const videoElm = useRef<HTMLVideoElement>(null);
  // What goes fullscreen: the video plus everything laid over it (the
  // Chroma444 canvas would not show if the <video> alone were fullscreen).
  const fullscreenElm = useRef<HTMLDivElement>(null);
  // Holds the direct 4:2:0 WebCodecs canvas (WebSocket) and Chroma444 overlay
  // canvas, both sized to the video's box.
  const videoCanvasHost = useRef<HTMLDivElement>(null);
  const chroma444Host = useRef<HTMLDivElement>(null);
  // RTP video track set (WebRTC); null for WebSocket, which renders directly
  // onto `videoCanvas` (4:2:0) or `chroma444` (4:4:4) without captureStream().
  const mediaStream = useKvmConnection(state => state.videoStream);
  const videoCanvas = useKvmConnection(state => state.client?.media?.videoCanvas ?? null);
  const [videoCanvasActive, setVideoCanvasActive] = useState(false);
  // Chroma444 4:4:4 rendering of this session, if the client decodes it.
  const chroma444 = useKvmConnection(state => state.client?.media?.chroma444 ?? null);
  const isConnected = useKvmConnection(state => state.status === "connected");
  const { canControl } = useKvmAccess();
  const controlMode = useSettingsStore(state => state.controlMode);
  const flashControlButton = useUiStore(state => state.flashControlButton);
  const canSend = canControl && isConnected;
  // A frozen picture (text recognition) takes the pointer and the keyboard
  // for itself: nothing reaches the target until it is left.
  const textRecognition = useTextRecognition(state => state.phase !== "off");
  const inputEnabled = canSend && controlMode && !textRecognition;
  const [videoElmPlaying, setVideoElmPlaying] = useState(false);
  const [isPointerLockActive, setIsPointerLockActive] = useState(false);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [isKeyboardLockActive, setIsKeyboardLockActive] = useState(false);

  // const isPointerLockPossible = window.location.protocol === "https:" || window.location.hostname === "localhost";
  // Pointer lock seems to work on all protocols?
  const [isPointerLockPossible, setIsPointerLockPossible] = useState(true);

  // Track if touch input has been detected - disable pointer lock for touch devices
  const [isTouchDevice, setIsTouchDevice] = useState(false);

  // Store hooks
  const settings = useSettingsStore();
  const { isVirtualKeyboardEnabled } = useHidStore();
  const {
    handlePhysicalKeyPress: handleKeyPress,
    syncModifiers,
    resetKeyboardState,
  } = useKeyboard();
  const {
    handleRelMouseMove,
    handleAbsMouseMove,
    handleMouseWheel,
    releaseRelativeMouse,
    resetMousePosition,
  } = useMouse();
  const {
    handleTouchStart,
    handleTouchMove,
    handleTouchEnd,
    handlePointerForVirtualCursor,
    isDragging,
    isScrolling,
    virtualCursorX,
    virtualCursorY,
    virtualCursorVisible,
  } = useTouchpad();
  const {
    setClientSize: setVideoClientSize,
    setSize: setVideoSize,
    width: videoWidth,
    height: videoHeight,
    clientWidth: videoClientWidth,
    clientHeight: videoClientHeight,
    hdmiState,
    chroma444Active,
    setChroma444Active,
    setChroma444Lagging,
    setCanNativeScale,
  } = useVideoStore();
  const isPlaying = videoCanvas ? videoCanvasActive || chroma444Active : videoElmPlaying;

  // A native non-passive listener is required to cancel browser scrolling.
  // macOS trackpad gestures arrive here as wheel events too. The Chroma444
  // canvas is pointer-events-none, so its events target this video as well.
  useEffect(() => {
    const video = videoElm.current;
    if (!video) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      if (!inputEnabled) return;
      syncModifiers(e);
      handleMouseWheel(e);
    };
    video.addEventListener("wheel", onWheel, { passive: false });
    return () => video.removeEventListener("wheel", onWheel);
  }, [inputEnabled, syncModifiers, handleMouseWheel]);

  // Outside control mode input stays with the browser, and the control button
  // says why nothing reaches the target. Moving the pointer is no attempt: it
  // crosses the video on its way to anywhere.
  useEffect(() => {
    const video = videoElm.current;
    if (!canSend || controlMode || textRecognition || !video) return;
    const abortController = new AbortController();
    const { signal } = abortController;
    const flash = () => flashControlButton();
    document.addEventListener(
      "keydown",
      e => {
        if (!e.repeat && !["Control", "Alt", "Shift", "Meta", "Escape"].includes(e.key)) flash();
      },
      { signal },
    );
    video.addEventListener("pointerdown", flash, { signal });
    video.addEventListener("wheel", flash, { signal, passive: true });
    return () => abortController.abort();
  }, [canSend, controlMode, textRecognition, flashControlButton]);

  // The snapshot belongs to this session and this view.
  useEffect(() => {
    if (!isConnected) return;
    return exitTextRecognition;
  }, [isConnected]);

  // Mount the direct WebCodecs canvas over <video> (WebSocket transport; handles both 4:2:0 and 4:4:4).
  useEffect(() => {
    const host = videoCanvasHost.current;
    if (!videoCanvas || !host) {
      setVideoCanvasActive(false);
      return;
    }
    return videoCanvas.mount(host, setVideoCanvasActive, setChroma444Active, setChroma444Lagging);
  }, [videoCanvas, setChroma444Active, setChroma444Lagging]);

  // Mount the Chroma444 canvas over the video; it covers the <video> (main
  // only) while main/aux pairs are being rendered.
  useEffect(() => {
    const host = chroma444Host.current;
    if (!chroma444 || !host) return;
    return chroma444.mount(host, setChroma444Active);
  }, [chroma444, setChroma444Active]);

  const transportKind = useKvmConnection(state => state.client?.kind ?? null);
  const sourceWidth = usePropertyStore(state => state.props.videoInputState?.width ?? 0);
  const sourceHeight = usePropertyStore(state => state.props.videoInputState?.height ?? 0);
  useEffect(() => {
    if (chroma444 && transportKind === "webrtc") chroma444.setSourceSize(sourceWidth, sourceHeight);
  }, [chroma444, transportKind, sourceWidth, sourceHeight]);
  const serverChroma444 = usePropertyStore(state => state.props.streamInfo?.chroma444 === true);
  useEffect(() => {
    if (chroma444 && transportKind === "webrtc") chroma444.setEnabled(serverChroma444);
  }, [chroma444, transportKind, serverChroma444]);
  const { incompatibleCodec } = useVideoCapability();

  // 1:1 mode: one stream pixel per device pixel. The CSS size is the
  // stream size divided by the device pixel ratio, so HiDPI screens don't
  // upscale it.
  const devicePixelRatio = useDevicePixelRatio();
  const nativeSize = useMemo<CSSProperties | null>(() => {
    if (!settings.nativeScale || !videoWidth || !videoHeight) return null;
    return {
      width: `${videoWidth / devicePixelRatio}px`,
      height: `${videoHeight / devicePixelRatio}px`,
    };
  }, [settings.nativeScale, videoWidth, videoHeight, devicePixelRatio]);

  // Fullscreen is the wrapper div, not the <video>, so the browser does not
  // scale the picture up for us: fill the screen on the limiting axis and
  // let aspect-ratio set the other, so the box stays the picture's box
  // (the pointer mapping and the overlays rely on that).
  const fullscreenSize = useMemo<CSSProperties | null>(() => {
    if (!isFullscreen || !videoWidth || !videoHeight) return null;
    return { width: `min(100vw, calc(100vh * ${videoWidth} / ${videoHeight}))` };
  }, [isFullscreen, videoWidth, videoHeight]);

  // In WebSocket direct-canvas mode <video> has no srcObject, so give it the
  // same aspect-fitted box inside fullscreenElm that a playing video stream gets.
  const directCanvasSize = useMemo<CSSProperties | null>(() => {
    if (!videoCanvas || isFullscreen || nativeSize || !videoWidth || !videoHeight) return null;
    return { width: `min(100cqw, calc(100cqh * ${videoWidth} / ${videoHeight}))` };
  }, [videoCanvas, isFullscreen, nativeSize, videoWidth, videoHeight]);

  // Offer the 1:1 toggle only where it changes the picture: measure the
  // normal fit (object-contain within the element) and compare it with
  // the native size, so every layout rule (HiDPI, zoom, min size, borders,
  // viewport) is accounted for. While 1:1 is on the element is native by
  // construction, so the toggle simply stays available to turn it off.
  const canNativeScale = useMemo(() => {
    if (settings.nativeScale) return true;
    if (!videoWidth || !videoHeight || !videoClientWidth || !videoClientHeight) return false;
    const fit = Math.min(videoClientWidth / videoWidth, videoClientHeight / videoHeight);
    // Displayed vs. native width, in CSS px; clientWidth is rounded.
    return Math.abs(fit - 1 / devicePixelRatio) * videoWidth > 1;
  }, [
    settings.nativeScale,
    videoWidth,
    videoHeight,
    videoClientWidth,
    videoClientHeight,
    devicePixelRatio,
  ]);
  useEffect(() => setCanNativeScale(canNativeScale), [canNativeScale, setCanNativeScale]);

  // HDMI and UI states
  const hdmiError = ["no_lock", "no_signal", "out_of_range"].includes(hdmiState);
  // After a signal loss the <video> still holds the old source's last frame,
  // and the new source's first frame is presented some hundred ms after the
  // input reports ready again (e.g. the cable moved to another computer):
  // keep loading (video hidden, loading overlay) until a frame is presented
  // after the error has cleared.
  const [isStale, setIsStale] = useState(false);
  if (hdmiError && !isStale) setIsStale(true);
  useEffect(() => {
    if (hdmiError || !isStale) return;
    if (videoCanvas) {
      return videoCanvas.onceNextFrame(() => flushSync(() => setIsStale(false)));
    }
    const video = videoElm.current;
    if (!video) return;
    // Committed within this rendering step, not a frame later.
    const handle = video.requestVideoFrameCallback(() => flushSync(() => setIsStale(false)));
    return () => video.cancelVideoFrameCallback(handle);
  }, [hdmiError, isStale, videoCanvas]);
  const isVideoLoading = !isPlaying || isStale;

  // Text recognition freezes the picture at once on a copy of the frame on
  // screen, until the device's snapshot is there; none while none is shown.
  const showsPicture = isConnected && !isVideoLoading && !hdmiError;
  useEffect(() => {
    if (!showsPicture) return;
    const host = videoCanvasHost.current;
    const video = videoElm.current;
    // WebSocket: decoded onto a canvas (2D, or WebGL for 4:2:0 and 4:4:4).
    // WebRTC: the <video>, also while a Chroma444 canvas covers it; it then
    // plays the double-width carrier.
    const source = videoCanvas
      ? canvasFrames(videoCanvas, () => host?.querySelector("canvas") ?? null)
      : video &&
        videoElementFrames(video, () => {
          const input = usePropertyStore.getState().props.videoInputState;
          return input?.width && input.height
            ? video.videoWidth * input.height > 1.5 * input.width * video.videoHeight
            : useVideoStore.getState().chroma444Active;
        });
    setFrameSource(source);
    return () => setFrameSource(null);
  }, [showsPicture, videoCanvas]);
  // A boolean selector: the other stream_info pushes (bitrate, viewers)
  // leave it unchanged and do not re-render the video view.
  const noCommonCodec = usePropertyStore(
    state => state.props.streamInfo?.state === StreamState.NO_COMMON_CODEC,
  );

  // Video-related
  const handleResize = useCallback(
    ({ width, height }: { width: number | undefined; height: number | undefined }) => {
      if (!videoElm.current) return;
      // Do something with width and height, e.g.:
      setVideoClientSize(width || 0, height || 0);
      setVideoSize(
        sourceWidth || videoElm.current.videoWidth,
        sourceHeight || videoElm.current.videoHeight,
      );
    },
    [setVideoClientSize, setVideoSize, sourceWidth, sourceHeight],
  );

  useResizeObserver({
    ref: videoElm as React.RefObject<HTMLElement>,
    onResize: handleResize,
  });

  const updateVideoSizeStore = useCallback(
    (videoElm: HTMLVideoElement) => {
      setVideoClientSize(videoElm.clientWidth, videoElm.clientHeight);
      setVideoSize(sourceWidth || videoElm.videoWidth, sourceHeight || videoElm.videoHeight);
    },
    [setVideoClientSize, setVideoSize, sourceWidth, sourceHeight],
  );

  const onVideoPlaying = useCallback(() => {
    setVideoElmPlaying(true);
    if (videoElm.current) updateVideoSizeStore(videoElm.current);
  }, [updateVideoSizeStore]);

  // The intrinsic size changes when the source switches mode (e.g. after an
  // EDID change): the element's box may keep the same aspect ratio, so the
  // resize observer does not fire, and `playing` does not repeat. The store is
  // what the InfoBar's resolution and absolute mouse mapping read.
  const onVideoResize = useCallback(() => {
    if (videoElm.current) updateVideoSizeStore(videoElm.current);
  }, [updateVideoSizeStore]);

  // On mount, get the video size
  useEffect(
    function updateVideoSizeOnMount() {
      if (videoElm.current) updateVideoSizeStore(videoElm.current);
    },
    [updateVideoSizeStore],
  );

  // Pointer lock and keyboard lock related
  const isFullscreenEnabled = document.fullscreenEnabled;

  const checkNavigatorPermissions = useCallback(async (permissionName: string) => {
    if (!navigator || !navigator.permissions || !navigator.permissions.query) {
      return false; // if can't query permissions, assume NOT granted
    }

    try {
      const name = permissionName as PermissionName;
      const { state } = await navigator.permissions.query({ name });
      return state === "granted";
    } catch {
      // Safari does not have pointer-lock permission, so just return true
      return true;
    }
  }, []);

  useEffect(() => {
    // check for "pointer-lock" permission on mount. If not granted, set isPointerLockPossible to false
    const checkPointerLockPermission = async () => {
      const isGranted = await checkNavigatorPermissions("pointer-lock");
      setIsPointerLockPossible(isGranted);
    };
    checkPointerLockPermission();
  }, [checkNavigatorPermissions]);

  const requestPointerLock = useCallback(async () => {
    if (
      !inputEnabled ||
      !isPointerLockPossible ||
      videoElm.current === null ||
      document.pointerLockElement
    )
      return;

    if (settings.mouseMode === "relative") {
      try {
        await videoElm.current.requestPointerLock();
      } catch {
        // ignore errors
      }
    }
  }, [inputEnabled, isPointerLockPossible, settings.mouseMode]);

  const requestKeyboardLock = useCallback(async () => {
    if (!inputEnabled || videoElm.current === null) return;

    const isKeyboardLockGranted = await checkNavigatorPermissions("keyboard-lock");

    if (isKeyboardLockGranted && navigator && "keyboard" in navigator) {
      try {
        // @ts-expect-error - keyboard lock is not supported in all browsers
        await navigator.keyboard.lock();
        setIsKeyboardLockActive(true);
      } catch {
        // ignore errors
      }
    }
  }, [inputEnabled, checkNavigatorPermissions, setIsKeyboardLockActive]);

  const releaseKeyboardLock = useCallback(async () => {
    if (navigator && "keyboard" in navigator) {
      try {
        // @ts-expect-error - keyboard unlock is not supported in all browsers
        await navigator.keyboard.unlock();
      } catch {
        // ignore errors
      }
      setIsKeyboardLockActive(false);
    }
  }, [setIsKeyboardLockActive]);

  useEffect(() => {
    if (!inputEnabled) return;
    const video = videoElm.current;
    return () => {
      void resetKeyboardState();
      void releaseKeyboardLock();
      if (video && document.pointerLockElement === video) {
        document.exitPointerLock();
      }
    };
  }, [inputEnabled, resetKeyboardState, releaseKeyboardLock]);

  useEffect(() => {
    if (!isPointerLockPossible || !videoElm.current) return;

    const handlePointerLockChange = () => {
      if (document.pointerLockElement === videoElm.current) {
        notifications.success("Pointer lock Enabled, press escape to unlock");
        setIsPointerLockActive(true);
      } else {
        if (settings.mouseMode === "relative") {
          releaseRelativeMouse();
        }
        notifications.success("Pointer lock Disabled");
        setIsPointerLockActive(false);
      }
    };

    const abortController = new AbortController();
    const signal = abortController.signal;

    document.addEventListener("pointerlockchange", handlePointerLockChange, { signal });

    return () => {
      abortController.abort();
    };
  }, [isPointerLockPossible, releaseRelativeMouse, settings.mouseMode]);

  const requestFullscreen = useCallback(async () => {
    if (!isFullscreenEnabled || !videoElm.current || !fullscreenElm.current) return;

    // per https://wicg.github.io/keyboard-lock/#system-key-press-handler
    // If keyboard lock is activated after fullscreen is already in effect, then the user my
    // see multiple messages about how to exit fullscreen. For this reason, we recommend that
    // developers call lock() before they enter fullscreen:
    await requestKeyboardLock();
    await requestPointerLock();

    await fullscreenElm.current.requestFullscreen({
      navigationUI: "show",
    });
  }, [isFullscreenEnabled, requestKeyboardLock, requestPointerLock]);

  // setup to release the keyboard lock anytime the fullscreen ends
  useEffect(() => {
    if (!videoElm.current) return;

    const handleFullscreenChange = () => {
      setIsFullscreen(document.fullscreenElement === fullscreenElm.current);
      if (!document.fullscreenElement) {
        releaseKeyboardLock();
      }
    };

    document.addEventListener("fullscreenchange", handleFullscreenChange);
    return () => document.removeEventListener("fullscreenchange", handleFullscreenChange);
  }, [releaseKeyboardLock]);

  const keyDownHandler = useCallback(
    (e: KeyboardEvent) => {
      e.preventDefault();
      syncModifiers(e);
      if (e.repeat) return;
      const code = getAdjustedKeyCode(e);
      const hidKey = keys[code];

      if (hidKey === undefined) {
        console.warn(`Key down not mapped: ${code}`);
        return;
      }

      // When pressing Meta without keyboard lock, some browsers won't deliver a
      // matching keyup once focus shifts away from the page. In that case, fall
      // back to a delayed release so the remote side does not get stuck.
      // Keep this disabled while keyboard lock is active, since the browser is
      // expected to deliver the full press/release sequence there.
      if (!isKeyboardLockActive && e.metaKey && hidKey < 0xe0) {
        setTimeout(() => {
          console.debug(`Forcing the meta key release of associated key: ${hidKey}`);
          handleKeyPress(hidKey, false);
        }, 100);
      }
      console.debug(`Key down: ${hidKey}`);
      handleKeyPress(hidKey, true);
    },
    [handleKeyPress, isKeyboardLockActive, syncModifiers],
  );

  const keyUpHandler = useCallback(
    async (e: KeyboardEvent) => {
      e.preventDefault();
      syncModifiers(e);
      const code = getAdjustedKeyCode(e);
      const hidKey = keys[code];

      if (hidKey === undefined) {
        console.warn(`Key up not mapped: ${code}`);
        return;
      }

      console.debug(`Key up: ${hidKey}`);
      handleKeyPress(hidKey, false);
    },
    [handleKeyPress, syncModifiers],
  );

  const videoKeyUpHandler = useCallback((e: KeyboardEvent) => {
    if (!videoElm.current) return;

    // In fullscreen mode in chrome & safari, the space key is used to pause/play the video
    // there is no way to prevent this, so we need to simply force play the video when it's paused.
    // Fix only works in chrome based browsers.
    if (e.code === "Space") {
      if (videoElm.current.srcObject && videoElm.current.paused) {
        console.debug("Force playing video");
        videoElm.current.play();
      }
    }
  }, []);

  const addStreamToVideoElm = useCallback(
    (mediaStream: MediaStream) => {
      if (!videoElm.current) return;
      const videoElmRefValue = videoElm.current;
      videoElmRefValue.srcObject = mediaStream;
      updateVideoSizeStore(videoElmRefValue);
    },
    [updateVideoSizeStore],
  );

  useEffect(
    function updateVideoStream() {
      if (!mediaStream) {
        if (videoElm.current) videoElm.current.srcObject = null;
        return;
      }
      // We set the as early as possible
      addStreamToVideoElm(mediaStream);
    },
    [addStreamToVideoElm, mediaStream],
  );

  // Setup Keyboard Events
  useEffect(
    function setupKeyboardEvents() {
      if (!inputEnabled) return;
      const abortController = new AbortController();
      const signal = abortController.signal;

      document.addEventListener("keydown", keyDownHandler, { signal });
      document.addEventListener("keyup", keyUpHandler, { signal });

      window.addEventListener("blur", resetKeyboardState, { signal });
      document.addEventListener("visibilitychange", resetKeyboardState, { signal });

      return () => {
        abortController.abort();
      };
    },
    [inputEnabled, keyDownHandler, keyUpHandler, resetKeyboardState],
  );

  // Setup Video Event Listeners
  useEffect(
    function setupVideoEventListeners() {
      const videoElmRefValue = videoElm.current;
      if (!videoElmRefValue) return;

      const abortController = new AbortController();
      const signal = abortController.signal;

      // To prevent the video from being paused when the user presses a space in fullscreen mode
      videoElmRefValue.addEventListener("keyup", videoKeyUpHandler, { signal });

      // We need to know when the video is playing to update state and video size
      videoElmRefValue.addEventListener("playing", onVideoPlaying, { signal });

      // Re-read the store when the stream's intrinsic size changes.
      videoElmRefValue.addEventListener("resize", onVideoResize, { signal });

      return () => {
        abortController.abort();
      };
    },
    [onVideoPlaying, onVideoResize, videoKeyUpHandler],
  );

  // Setup Mouse Events
  useEffect(
    function setMouseModeEventListeners() {
      if (!inputEnabled) return;
      const abortController = new AbortController();
      const signal = abortController.signal;

      if (settings.mouseMode === "relative") {
        const releaseMouseButtons = () => {
          releaseRelativeMouse();
        };

        const handleVisibilityChange = () => {
          if (document.visibilityState === "hidden") {
            releaseRelativeMouse();
          }
        };

        window.addEventListener("blur", releaseMouseButtons, { signal });
        document.addEventListener("visibilitychange", handleVisibilityChange, { signal });

        return () => {
          abortController.abort();
          releaseRelativeMouse();
        };
      }

      // Reset the mouse position when the window is blurred or the document is hidden
      window.addEventListener("blur", resetMousePosition, { signal });
      document.addEventListener("visibilitychange", resetMousePosition, { signal });

      return () => {
        abortController.abort();
      };
    },
    [inputEnabled, releaseRelativeMouse, resetMousePosition, settings.mouseMode],
  );

  const containerRef = useRef<HTMLDivElement>(null);

  const hasNoAutoPlayPermissions = useMemo(() => {
    if (videoCanvas) return false;
    if (!isConnected) return false;
    if (isPlaying) return false;
    if (hdmiError) return false;
    if (videoHeight === 0 || videoWidth === 0) return false;
    return true;
  }, [hdmiError, isConnected, isPlaying, videoCanvas, videoHeight, videoWidth]);

  const showPointerLockBar = useMemo(() => {
    // Kept over a frozen picture: the bar's row going away would move the
    // video, and the picture over it, from where the user saw it.
    if (!canSend || !controlMode) return false;
    // Don't show pointer lock bar on touch devices
    if (isTouchDevice) return false;
    if (settings.mouseMode !== "relative") return false;
    if (!isPointerLockPossible) return false;
    if (isPointerLockActive) return false;
    if (isVideoLoading) return false;
    if (!isPlaying) return false;
    if (videoHeight === 0 || videoWidth === 0) return false;
    return true;
  }, [
    canSend,
    controlMode,
    isTouchDevice,
    isPlaying,
    isPointerLockActive,
    isPointerLockPossible,
    isVideoLoading,
    settings.mouseMode,
    videoHeight,
    videoWidth,
  ]);

  const sendPointerToDevice =
    settings.mouseMode === "relative" ? handleRelMouseMove : handleAbsMouseMove;

  // Calculate the virtual cursor's screen position for display
  // Returns position relative to the video element's bounding box
  // The client size is only known once the video element is measured.
  const virtualCursorPosition = useMemo(() => {
    if (!videoClientWidth || !videoClientHeight || !videoWidth || !videoHeight) {
      return { x: 0, y: 0, visible: false };
    }

    // Calculate effective video area (accounting for letterboxing/pillarboxing)
    const videoElementAspectRatio = videoClientWidth / videoClientHeight;
    const videoStreamAspectRatio = videoWidth / videoHeight;

    let effectiveWidth = videoClientWidth;
    let effectiveHeight = videoClientHeight;
    let offsetX = 0;
    let offsetY = 0;

    if (videoElementAspectRatio > videoStreamAspectRatio) {
      // Pillarboxing: black bars on left and right
      effectiveWidth = videoClientHeight * videoStreamAspectRatio;
      offsetX = (videoClientWidth - effectiveWidth) / 2;
    } else if (videoElementAspectRatio < videoStreamAspectRatio) {
      // Letterboxing: black bars on top and bottom
      effectiveHeight = videoClientWidth / videoStreamAspectRatio;
      offsetY = (videoClientHeight - effectiveHeight) / 2;
    }

    // Convert HID coordinates (0-32767) to coordinates relative to video element
    const x = offsetX + (virtualCursorX / 32767) * effectiveWidth;
    const y = offsetY + (virtualCursorY / 32767) * effectiveHeight;

    return { x, y, visible: true };
  }, [
    videoClientWidth,
    videoClientHeight,
    videoWidth,
    videoHeight,
    virtualCursorX,
    virtualCursorY,
  ]);

  const videoOverlayBounds = useMemo<CSSProperties | null>(() => {
    if (!videoClientWidth || !videoClientHeight) return null;

    return {
      // max(): an overflowing 1:1 video is start-aligned, not centered.
      left: `max(0px, calc(50% - ${videoClientWidth / 2}px))`,
      top: `max(0px, calc(50% - ${videoClientHeight / 2}px))`,
      width: `${videoClientWidth}px`,
      height: `${videoClientHeight}px`,
    };
  }, [videoClientWidth, videoClientHeight]);

  const virtualCursorFill = isDragging
    ? "#ef4444" // red-500
    : isScrolling
      ? "#22c55e" // green-500
      : "white";

  return (
    <div className="grid h-full min-h-0 w-full min-w-0 grid-rows-[auto_minmax(0,1fr)_auto]">
      <div className="flex min-h-[2.46875rem] flex-col">
        {/* Anchors the unpinned macro bar, shown over the video. */}
        <div className="relative flex flex-col">
          <fieldset disabled={!isConnected} className="contents">
            <Actionbar
              requestFullscreen={requestFullscreen}
              audioPlaybackAllowed={audioPlaybackAllowed}
            />
            {canControl && <MacroBar />}
          </fieldset>
        </div>
      </div>

      <div ref={containerRef} className="min-h-0 overflow-clip">
        <div className="relative h-full">
          <div
            className={cx(
              "absolute inset-0 -z-0 bg-blue-50/40 opacity-80 dark:bg-slate-800/40",
              "bg-[radial-gradient(var(--color-blue-300)_0.5px,transparent_0.5px),radial-gradient(var(--color-blue-300)_0.5px,transparent_0.5px)] dark:bg-[radial-gradient(var(--color-slate-700)_0.5px,transparent_0.5px),radial-gradient(var(--color-slate-700)_0.5px,transparent_0.5px)]",
              "bg-position-[0_0,10px_10px]",
              "bg-size-[20px_20px]",
            )}
          />
          <div className="flex h-full flex-col">
            <div className="relative min-h-0 grow overflow-clip">
              <div className="flex h-full min-h-0 flex-col">
                {/* Keep fixed rows for the optional controls. Auto-placement
                    changes the video's track when these mount after login. */}
                <div className="grid min-h-0 grow grid-rows-[auto_minmax(0,1fr)_auto] overflow-clip">
                  {/* In relative mouse mode and under https, we enable the pointer lock, and to do so we need a bar to show the user to click on the video to enable mouse control */}
                  <div>
                    <PointerLockBar show={showPointerLockBar} />
                  </div>
                  <div
                    className={cx(
                      "relative flex min-h-0 min-w-0 items-center justify-center overflow-clip md:mx-4 md:my-2",
                      isVirtualKeyboardEnabled ? "mx-1 mt-1.5 mb-0.5" : "mx-4 my-2",
                    )}
                  >
                    <div
                      ref={fullscreenElm}
                      style={!nativeSize ? { containerType: "size" } : undefined}
                      className={cx(
                        "relative flex h-full min-h-0 w-full min-w-0",
                        // 1:1 scrolls instead of shrinking; "safe" keeps an
                        // overflowing video reachable from its top-left.
                        nativeSize
                          ? "items-center-safe justify-center-safe overflow-auto [image-rendering:pixelated]"
                          : "items-center justify-center",
                      )}
                    >
                      <video
                        ref={videoElm}
                        onPointerMove={e => {
                          if (!inputEnabled) return;
                          syncModifiers(e.nativeEvent);
                          handlePointerForVirtualCursor(e);
                          sendPointerToDevice(e);
                        }}
                        onPointerDown={e => {
                          if (!inputEnabled) return;
                          syncModifiers(e.nativeEvent);
                          handlePointerForVirtualCursor(e);
                          sendPointerToDevice(e);

                          if (
                            e.pointerType === "mouse" &&
                            e.button === 0 &&
                            !isTouchDevice &&
                            settings.mouseMode === "relative" &&
                            isPointerLockPossible &&
                            !isPointerLockActive &&
                            !document.pointerLockElement
                          ) {
                            requestPointerLock();
                          }
                        }}
                        onPointerUp={e => {
                          if (!inputEnabled) return;
                          syncModifiers(e.nativeEvent);
                          handlePointerForVirtualCursor(e);
                          sendPointerToDevice(e);
                        }}
                        onTouchStart={e => {
                          if (!inputEnabled) return;
                          setIsTouchDevice(true);
                          handleTouchStart(e);
                        }}
                        onTouchMove={inputEnabled ? handleTouchMove : undefined}
                        onTouchEnd={inputEnabled ? handleTouchEnd : undefined}
                        onClick={() => {
                          // Don't request pointer lock on touch devices
                          if (!inputEnabled || isTouchDevice) return;
                          if (settings.mouseMode === "relative") {
                            if (
                              isPointerLockPossible &&
                              !isPointerLockActive &&
                              !document.pointerLockElement
                            ) {
                              requestPointerLock();
                            }
                          }
                        }}
                        onContextMenu={inputEnabled ? e => e.preventDefault() : undefined}
                        autoPlay
                        controls={false}
                        onEmptied={() => setVideoElmPlaying(false)}
                        onPlaying={onVideoPlaying}
                        onPlay={onVideoPlaying}
                        muted
                        playsInline
                        disablePictureInPicture
                        controlsList="nofullscreen"
                        style={{
                          touchAction: inputEnabled ? "none" : "auto",
                          aspectRatio:
                            videoWidth && videoHeight
                              ? `${videoWidth} / ${videoHeight}`
                              : undefined,
                          ...directCanvasSize,
                          ...fullscreenSize,
                          ...nativeSize,
                        }}
                        className={cx(
                          "bg-black/50 object-contain",
                          nativeSize
                            ? "max-w-none flex-none" // preflight caps <video> at max-width: 100%
                            : "max-h-full max-w-full",
                          {
                            "cursor-none": inputEnabled && settings.isCursorHidden,
                            // No fade-in: the picture appears with its first
                            // presented frame (a fade or transition on opacity
                            // would also hold the old source's frame visible).
                            "opacity-0": isVideoLoading || hdmiError || !isConnected,
                            "opacity-60!": showPointerLockBar,
                            "shadow-xs": !isVideoLoading,
                            // A border would eat into the 1:1 content box.
                            "border border-slate-800/30 dark:border-slate-300/20":
                              isPlaying && !nativeSize,
                          },
                        )}
                      />
                      <div
                        ref={videoCanvasHost}
                        style={videoOverlayBounds ?? undefined}
                        className={cx("pointer-events-none absolute", {
                          "inset-0": !videoOverlayBounds,
                          invisible:
                            !videoCanvasActive ||
                            (Boolean(chroma444) && chroma444Active) ||
                            isVideoLoading ||
                            hdmiError ||
                            !isConnected,
                        })}
                      />
                      <div
                        ref={chroma444Host}
                        style={videoOverlayBounds ?? undefined}
                        className={cx("pointer-events-none absolute", {
                          "inset-0": !videoOverlayBounds,
                          invisible:
                            !chroma444Active || isVideoLoading || hdmiError || !isConnected,
                        })}
                      />
                      {/* Virtual cursor for touch mode - positioned relative to video element */}
                      {inputEnabled &&
                        isPlaying &&
                        settings.mouseMode === "absolute" &&
                        virtualCursorVisible &&
                        virtualCursorPosition.visible && (
                          <div
                            className="pointer-events-none absolute z-10"
                            style={{
                              // Position relative to the video element within the flex container
                              // The video is centered, so we calculate position based on video's actual rendered size
                              left: `calc(max(0px, 50% - ${videoClientWidth / 2}px) + ${virtualCursorPosition.x}px)`,
                              top: `calc(max(0px, 50% - ${videoClientHeight / 2}px) + ${virtualCursorPosition.y}px)`,
                              transform: "translate(-2px, -2px)",
                            }}
                          >
                            {/* Cursor arrow shape */}
                            <svg
                              width="20"
                              height="24"
                              viewBox="0 0 20 24"
                              fill="none"
                              xmlns="http://www.w3.org/2000/svg"
                              className="drop-shadow-md"
                            >
                              <path
                                d="M2 2L2 20L6.5 15.5L10 22L13 20.5L9.5 14L16 14L2 2Z"
                                fill={virtualCursorFill}
                                stroke="black"
                                strokeWidth="1.5"
                                strokeLinejoin="round"
                              />
                            </svg>
                          </div>
                        )}
                      <div className="pointer-events-none absolute inset-0">
                        <div className="relative h-full w-full rounded-md">
                          <HDMIErrorOverlay show={isConnected && hdmiError} hdmiState={hdmiState} />
                          <NoCommonCodecOverlay
                            show={
                              isConnected &&
                              !hdmiError &&
                              (noCommonCodec || incompatibleCodec !== null)
                            }
                            incompatibleCodec={incompatibleCodec}
                          />
                        </div>
                      </div>
                      <div
                        style={{
                          animationDuration: "500ms",
                          ...(videoOverlayBounds ?? {}),
                        }}
                        className={cx(
                          "animate-slideUpFade pointer-events-none absolute flex items-center justify-center",
                          { "inset-0": !videoOverlayBounds },
                        )}
                      >
                        <div className="relative h-full w-full rounded-md">
                          <LoadingVideoOverlay
                            show={
                              isConnected &&
                              isVideoLoading &&
                              !hdmiError &&
                              !noCommonCodec &&
                              incompatibleCodec === null
                            }
                          />
                          <NoAutoplayPermissionsOverlay
                            show={
                              isConnected && hasNoAutoPlayPermissions && incompatibleCodec === null
                            }
                            onPlayClick={() => {
                              videoElm.current?.play();
                            }}
                          />
                        </div>
                      </div>
                      {textRecognition && <TextRecognitionOverlay bounds={videoOverlayBounds} />}
                      {/* Connection status overlays cover the full video player area */}
                      <div className="pointer-events-none absolute inset-0 z-10">
                        <div className="relative h-full w-full">{connectionStatusOverlay}</div>
                      </div>
                    </div>
                  </div>
                  {/* Contain the keyboard's negative exit margin so a hidden
                      keyboard cannot increase the video track's height. */}
                  <div className="flow-root">{canControl && <VirtualKeyboard />}</div>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
      <div>
        <InfoBar />
      </div>
    </div>
  );
}
