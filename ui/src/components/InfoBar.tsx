import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ExclamationTriangleIcon } from "@heroicons/react/16/solid";

import { Button } from "@/components/Button";
import ConnectionStatus from "@/components/ConnectionStatus";
import VideoInputStatus from "@/components/VideoInputStatus";
import { usbStateText } from "@/lib/usbStateText";
import { cx } from "@/tv";
import {
  useHidStore,
  useMouseStore,
  useSettingsStore,
  useUiStore,
  useVideoStore,
  VideoState,
} from "@/hooks/stores";
import { keys, modifiers } from "@/keyboardMappings";
import { useConnectionLatency } from "@/hooks/useConnectionLatency";
import { useConnectionState, useKvmAccess, useKvmConnection } from "@/hooks/useKvmClient";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { useCanReadProperty, useProperty } from "@/hooks/useProperty";
import type { TransportKind } from "@/api/transport";
import { StreamState } from "@/api/gen/video_pb";
import { CODEC_LABELS } from "@/api/video-capability";
import { streamBitrateLabel } from "@/lib/videoDiagnostics";

/** Above this round trip the latency is shown as a warning. */
const HIGH_LATENCY_MS = 100;

const TRANSPORT_LABELS: Record<TransportKind, string> = {
  webrtc: "WebRTC",
  websocket: "WebSocket",
};

export default function InfoBar() {
  const { t } = useTranslation();
  const { keysDownState, isVirtualKeyboardEnabled, isPasteInProgress, keyboardLedState, usbState } =
    useHidStore();
  const { mouseX, mouseY, mouseMove } = useMouseStore();
  const [isMobileViewport, setIsMobileViewport] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth < 768 : false,
  );

  const videoClientSize = useVideoStore(
    (state: VideoState) => `${Math.round(state.clientWidth)}x${Math.round(state.clientHeight)}`,
  );

  const videoSize = useVideoStore((state: VideoState) =>
    Number.isFinite(state.width) &&
    Number.isFinite(state.height) &&
    state.width > 0 &&
    state.height > 0
      ? `${Math.round(state.width)}x${Math.round(state.height)}`
      : null,
  );

  const inputFps = useProperty("videoInputState")?.framesPerSecond;

  // What the encoder is running for the current viewers, pushed as
  // Property.stream_info. No codec = it is not running (e.g. no signal).
  const streamInfo = useProperty("streamInfo");
  // Chroma444 is per viewer: the server may run it for another client while
  // this one only decodes main.
  const chroma444Active = useVideoStore(state => state.chroma444Active);
  // A hint that 4:4:4 is too heavy for this browser. Only an admin can change
  // the (shared) setting, so only an admin gets the shortcut to it.
  const chroma444Lagging = useVideoStore(state => state.chroma444Lagging);
  const { canAdmin } = useKvmAccess();
  const { navigateTo } = useDeviceUiNavigation();
  const transportKind = useKvmConnection(state => state.client?.kind ?? null);
  const connectionState = useConnectionState();
  const isConnected = connectionState === "connected";
  const isConnecting = connectionState === "new" || connectionState === "connecting";
  const latency = useConnectionLatency();
  const toggleSidebarView = useUiStore(state => state.toggleSidebarView);
  const setDisableVideoFocusTrap = useUiStore(state => state.setDisableVideoFocusTrap);
  // While a status panel is open, keys stay in the page, not on the video.
  const openPanels = useRef(new Set<string>());
  const panelOpenChange = useCallback(
    (name: string, open: boolean) => {
      if (open === openPanels.current.has(name)) return;
      if (open) openPanels.current.add(name);
      else openPanels.current.delete(name);
      const any = openPanels.current.size > 0;
      setTimeout(() => setDisableVideoFocusTrap(any), 0);
    },
    [setDisableVideoFocusTrap],
  );
  const { debugMode, mouseMode, showPressedKeys } = useSettingsStore();
  // Held keys, lock LEDs and the USB state are for sessions that operate the
  // target (control tier); a read_only session never receives them.
  const canReadKeys = useCanReadProperty("keysDownState");
  const canReadLeds = useCanReadProperty("keyboardLedState");
  const canReadUsb = useCanReadProperty("usbState");

  const streamLabel = useMemo(() => {
    if (!streamInfo) return null;
    if (streamInfo.state === StreamState.NO_COMMON_CODEC) return t("StreamInfo.NoCommonCodec");
    if (streamInfo.codec === undefined) return null;
    return [CODEC_LABELS[streamInfo.codec], streamBitrateLabel(t, streamInfo)].join(", ");
  }, [streamInfo, t]);
  const show444 =
    Boolean(streamInfo?.chroma444) && streamInfo?.codec !== undefined && chroma444Active;

  const { hdmiState } = useVideoStore();

  useEffect(() => {
    const updateViewportMode = () => {
      setIsMobileViewport(window.innerWidth < 768);
    };

    updateViewportMode();
    window.addEventListener("resize", updateViewportMode);

    return () => {
      window.removeEventListener("resize", updateViewportMode);
    };
  }, []);

  const displayKeys = useMemo(() => {
    if (!showPressedKeys || !canReadKeys) return "";

    const activeModifierMask = keysDownState.modifier || 0;
    const keysDown = keysDownState.keys || [];
    const modifierNames = Object.entries(modifiers)
      .filter(([_, mask]) => (activeModifierMask & mask) !== 0)
      .map(([name, _]) => name);
    const keyNames = Object.entries(keys)
      .filter(([_, value]) => keysDown.includes(value))
      .map(([name, _]) => name);

    return [...modifierNames, ...keyNames].join(", ");
  }, [keysDownState, showPressedKeys, canReadKeys]);

  return (
    <div className="bg-white border-t border-t-slate-800/30 text-slate-800 dark:border-t-slate-300/20 dark:bg-slate-900 dark:text-slate-300">
      <div className="flex min-h-[1.5625rem] flex-wrap items-stretch justify-between gap-1">
        <div className="flex items-center">
          <div className="flex h-full flex-wrap items-center pl-2 gap-x-4">
            {!isMobileViewport || !isVirtualKeyboardEnabled ? (
              <>
                <div className="flex items-center self-stretch divide-x divide-slate-800/20 text-xs dark:divide-slate-300/20 [&>*]:flex [&>*]:items-center [&>*]:px-2 [&>*:first-child]:pl-0">
                  {isConnected ? (
                    <button
                      type="button"
                      title={t("InfoBar.LatencyStats")}
                      className={cx(
                        // Room for "9999 ms", so a changing value does not move what follows.
                        "min-w-[calc(7ch+0.5rem)] cursor-pointer font-semibold whitespace-nowrap tabular-nums hover:underline",
                        latency === null
                          ? undefined
                          : latency > HIGH_LATENCY_MS
                            ? "text-yellow-600 dark:text-yellow-400"
                            : "text-green-600 dark:text-green-400",
                      )}
                      onClick={e => {
                        // Keys would otherwise go to this focused button, not the target.
                        e.currentTarget.blur();
                        toggleSidebarView("connection-stats");
                      }}
                    >
                      {latency === null ? "--" : latency < 1 ? "<1" : Math.round(latency)}
                      {t("ConnectionStats.Unit.Milliseconds")}
                    </button>
                  ) : isConnecting ? (
                    <span className="font-semibold">{t("ConnectionStatus.Connecting")}</span>
                  ) : (
                    <span className="font-semibold text-red-600 dark:text-red-400">
                      {t("ConnectionStatus.Disconnected")}
                    </span>
                  )}

                  {isConnected && transportKind ? (
                    <span>{TRANSPORT_LABELS[transportKind]}</span>
                  ) : null}

                  <VideoInputStatus
                    label={
                      isConnected && hdmiState === "ready" && videoSize
                        ? inputFps
                          ? `${videoSize} @ ${Math.round(inputFps)} Hz`
                          : videoSize
                        : undefined
                    }
                    onOpenChange={panelOpenChange}
                  />

                  {streamLabel ? (
                    // A flex row: text and the warning are separate items, so
                    // the space between them is the gap, not a trailing blank.
                    <span className="gap-x-1">
                      {!show444
                        ? streamLabel
                        : chroma444Lagging
                          ? `${streamLabel},`
                          : `${streamLabel}, 4:4:4`}
                      {show444 && chroma444Lagging ? (
                        // Shown at once on hover, focus or tap: a native title
                        // tooltip only appears after a delay, and never on touch.
                        <span className="group relative flex items-center">
                          <button
                            type="button"
                            aria-describedby="chroma444-lag-tip"
                            className="flex cursor-help items-center gap-x-1 rounded-sm font-bold text-amber-600 focus:outline-hidden focus-visible:ring-2 focus-visible:ring-blue-700 dark:text-amber-400"
                          >
                            4:4:4
                            <ExclamationTriangleIcon className="h-3.5 w-3.5" />
                          </button>
                          {/* Padding, not a margin, bridges the gap so the
                              pointer can move into the tip without closing it. */}
                          <span
                            id="chroma444-lag-tip"
                            role="tooltip"
                            className="absolute bottom-full left-0 z-20 hidden pb-1 group-focus-within:block group-hover:block"
                          >
                            <span className="flex w-64 flex-col items-start gap-y-2 rounded-md border border-slate-800/20 bg-white p-2 text-xs font-normal whitespace-normal text-slate-800 shadow-lg dark:border-slate-300/20 dark:bg-slate-800 dark:text-slate-200">
                              {t(
                                canAdmin
                                  ? "InfoBar.Chroma444Lag.Admin"
                                  : "InfoBar.Chroma444Lag.Viewer",
                              )}
                              {canAdmin ? (
                                <Button
                                  size="XS"
                                  theme="light"
                                  text={t("VideoOverlay.NoCommonCodec.Settings")}
                                  onClick={() => {
                                    // Keys would otherwise stay on the tip, not the target.
                                    if (document.activeElement instanceof HTMLElement) {
                                      document.activeElement.blur();
                                    }
                                    navigateTo("/settings/encoding");
                                  }}
                                />
                              ) : null}
                            </span>
                          </span>
                        </span>
                      ) : null}
                    </span>
                  ) : null}

                  <ConnectionStatus onOpenChange={panelOpenChange} />
                </div>

                {debugMode ? (
                  <div className="flex gap-x-1">
                    <span className="text-xs font-semibold">{t("InfoBar.VideoSize")}</span>
                    <span className="text-xs">{videoClientSize}</span>
                  </div>
                ) : null}

                {debugMode && mouseMode == "absolute" ? (
                  <div className="flex w-[8.125rem] items-center gap-x-1">
                    <span className="text-xs font-semibold">{t("InfoBar.Pointer")}</span>
                    <span className="text-xs">
                      {mouseX},{mouseY}
                    </span>
                  </div>
                ) : null}

                {debugMode && mouseMode == "relative" ? (
                  <div className="flex w-[7.375rem] items-center gap-x-1">
                    <span className="text-xs font-semibold">{t("InfoBar.LastMove")}</span>
                    <span className="text-xs">
                      {mouseMove
                        ? `${mouseMove.x},${mouseMove.y} ${mouseMove.buttons ? `(${mouseMove.buttons})` : ""}`
                        : t("Common.NotAvailable")}
                    </span>
                  </div>
                ) : null}

                {debugMode && canReadUsb && (
                  <div className="flex w-39 items-center gap-x-1">
                    <span className="text-xs font-semibold">{t("InfoBar.UsbState")}</span>
                    <span className="text-xs">{usbStateText(t, usbState)}</span>
                  </div>
                )}
                {debugMode && (
                  <div className="flex w-39 items-center gap-x-1">
                    <span className="text-xs font-semibold">{t("InfoBar.HdmiState")}</span>
                    <span className="text-xs">{t(`InfoBar.HdmiStates.${hdmiState}`)}</span>
                  </div>
                )}
                {isPasteInProgress && (
                  <div className="flex w-39 items-center gap-x-1">
                    <span className="text-xs font-semibold">{t("InfoBar.PasteMode")}</span>
                    <span className="text-xs">{t("InfoBar.PasteEnabled")}</span>
                  </div>
                )}
              </>
            ) : null}
          </div>
        </div>
        {(canReadKeys || canReadLeds) && (!isMobileViewport || isVirtualKeyboardEnabled) ? (
          <div className="flex items-center divide-x first:divide-l divide-slate-800/20 dark:divide-slate-300/20">
            {displayKeys && (
              <div className="min-w-0 p-1 px-1.5 text-xs font-semibold">{displayKeys}</div>
            )}
            <div
              className={cx(
                "shrink-0 p-1 px-1.5 text-xs",
                keyboardLedState.caps_lock
                  ? "text-black dark:text-white"
                  : "text-slate-800/20 dark:text-slate-300/20",
              )}
            >
              {t("InfoBar.CapsLock")}
            </div>
            <div
              className={cx(
                "shrink-0 p-1 px-1.5 text-xs",
                keyboardLedState.num_lock
                  ? "text-black dark:text-white"
                  : "text-slate-800/20 dark:text-slate-300/20",
              )}
            >
              {t("InfoBar.NumLock")}
            </div>
            <div
              className={cx(
                "shrink-0 p-1 px-1.5 text-xs",
                keyboardLedState.scroll_lock
                  ? "text-black dark:text-white"
                  : "text-slate-800/20 dark:text-slate-300/20",
              )}
            >
              {t("InfoBar.ScrollLock")}
            </div>
            {keyboardLedState.compose ? (
              <div className="shrink-0 p-1 px-1.5 text-xs">{t("InfoBar.Compose")}</div>
            ) : null}
            {keyboardLedState.kana ? (
              <div className="shrink-0 p-1 px-1.5 text-xs">{t("InfoBar.Kana")}</div>
            ) : null}
            {keyboardLedState.shift ? (
              <div className="shrink-0 p-1 px-1.5 text-xs">Shift</div>
            ) : null}
          </div>
        ) : null}
      </div>
    </div>
  );
}
