import { create } from "zustand";
import { createJSONStorage, persist } from "zustand/middleware";
import i18n from "i18next";

import type { TransportKind } from "@/api/index";
import { MacroPhase, type MacroEvent } from "@/api/gen/input_pb";
import { normalizeScrollSensitivity, type ScrollMode } from "@/lib/wheel";
import {
  DEFAULT_KEY_REMAP,
  detectKeyboardPlatform,
  normalizeKeyRemap,
  type KeyRemap,
  type KeyRemapPreset,
  type RemappableModifier,
} from "@/lib/keyboardRemap";
import notifications from "@/notifications";

// Utility function to append stats to a Map
const appendStatToMap = <T extends { timestamp: number }>(
  stat: T,
  prevMap: Map<number, T>,
  maxEntries = 130,
): Map<number, T> => {
  if (prevMap.size > maxEntries) {
    const firstKey = prevMap.keys().next().value;
    if (firstKey !== undefined) {
      prevMap.delete(firstKey);
    }
  }

  const date = Math.floor(stat.timestamp / 1000);
  const newStat = { ...prevMap.get(date), ...stat };
  return new Map(prevMap).set(date, newStat);
};

// Constants and types
export type AvailableSidebarViews = "connection-stats";
export type AvailableTerminalTypes = "kvm" | "none";

export interface UIState {
  sidebarView: AvailableSidebarViews | null;
  setSidebarView: (view: AvailableSidebarViews | null) => void;

  disableVideoFocusTrap: boolean;
  setDisableVideoFocusTrap: (enabled: boolean) => void;

  /** The macro line, opened for now; `macroBarPinned` keeps it up for good. */
  macroBarOpen: boolean;
  setMacroBarOpen: (open: boolean) => void;

  toggleSidebarView: (view: AvailableSidebarViews) => void;

  isAttachedVirtualKeyboardVisible: boolean;
  setAttachedVirtualKeyboardVisibility: (enabled: boolean) => void;

  terminalType: AvailableTerminalTypes;
  setTerminalType: (type: UIState["terminalType"]) => void;

  /** Input was attempted outside control mode: the control button flashes. */
  controlFlashing: boolean;
  flashControlButton: () => void;
}

const CONTROL_FLASH_MS = 1000;

export const useUiStore = create<UIState>((set, get) => ({
  controlFlashing: false,
  flashControlButton: () => {
    if (get().controlFlashing) return;
    set({ controlFlashing: true });
    // The button is out of sight in fullscreen.
    if (document.fullscreenElement) {
      notifications.info(i18n.t("ControlMode.OffInFullscreen"), { id: "control-mode-off" });
    }
    setTimeout(() => set({ controlFlashing: false }), CONTROL_FLASH_MS);
  },

  terminalType: "none",
  setTerminalType: (type: UIState["terminalType"]) => set({ terminalType: type }),

  macroBarOpen: false,
  setMacroBarOpen: open => set({ macroBarOpen: open }),

  sidebarView: null,
  setSidebarView: (view: AvailableSidebarViews | null) => set({ sidebarView: view }),

  disableVideoFocusTrap: false,
  setDisableVideoFocusTrap: (enabled: boolean) => set({ disableVideoFocusTrap: enabled }),

  toggleSidebarView: view =>
    set(state => {
      if (state.sidebarView === view) {
        return { sidebarView: null };
      } else {
        return { sidebarView: view };
      }
    }),

  isAttachedVirtualKeyboardVisible: true,
  setAttachedVirtualKeyboardVisibility: (enabled: boolean) =>
    set({ isAttachedVirtualKeyboardVisible: enabled }),
}));

/**
 * WebRTC transport telemetry for the Connection Stats sidebar.
 *
 * Everything else that used to live here — the peer connection, the rpc /
 * hidrpc data channels, the media streams, the pushed `streamInfo` and the
 * `bweEstimate` samples — is gone with the JSON-RPC protocol. The session
 * itself lives in `@/hooks/useKvmClient`, media streams in that same store,
 * and stream info is now `Property.stream_info`. `bweEstimate` has no
 * successor in the protobuf protocol at all (see rpc-map.md), so the sidebar
 * no longer charts it. The nominated local/remote ICE candidate maps went the
 * same way: their only reader was the TURN-in-use detection Phase E removed.
 *
 * These maps only fill up on the WebRTC transport: they come from
 * `RTCPeerConnection.getStats()`, which the WebSocket transport has no
 * equivalent of.
 */
export interface WsConnectionStat {
  timestamp: number;
  roundTripTimeMs?: number;
  jitterMs?: number;
  decodeDelayMs?: number;
  frameDropRate?: number;
  framesPerSecond?: number;
}

export interface AutoBitrateStat {
  timestamp: number;
  targetKbps: number;
}

export interface RTCState {
  inboundRtpStats: Map<number, RTCInboundRtpStreamStats>;
  appendInboundRtpStats: (stats: RTCInboundRtpStreamStats) => void;
  clearInboundRtpStats: () => void;

  candidatePairStats: Map<number, RTCIceCandidatePairStats>;
  appendCandidatePairStats: (stats: RTCIceCandidatePairStats) => void;
  clearCandidatePairStats: () => void;

  wsStats: Map<number, WsConnectionStat>;
  appendWsStats: (stats: WsConnectionStat) => void;
  clearWsStats: () => void;

  autoBitrateStats: Map<number, AutoBitrateStat>;
  appendAutoBitrateStats: (stats: AutoBitrateStat) => void;
  clearAutoBitrateStats: () => void;
}

export const useRTCStore = create<RTCState>(set => ({
  inboundRtpStats: new Map(),
  appendInboundRtpStats: (stats: RTCInboundRtpStreamStats) => {
    set(prevState => ({
      inboundRtpStats: appendStatToMap(stats, prevState.inboundRtpStats),
    }));
  },
  clearInboundRtpStats: () => set({ inboundRtpStats: new Map() }),

  candidatePairStats: new Map(),
  appendCandidatePairStats: (stats: RTCIceCandidatePairStats) => {
    set(prevState => ({
      candidatePairStats: appendStatToMap(stats, prevState.candidatePairStats),
    }));
  },
  clearCandidatePairStats: () => set({ candidatePairStats: new Map() }),

  wsStats: new Map(),
  appendWsStats: (stats: WsConnectionStat) => {
    set(prevState => ({
      wsStats: appendStatToMap(stats, prevState.wsStats),
    }));
  },
  clearWsStats: () => set({ wsStats: new Map() }),

  autoBitrateStats: new Map(),
  appendAutoBitrateStats: (stats: AutoBitrateStat) => {
    set(prevState => ({
      autoBitrateStats: appendStatToMap(stats, prevState.autoBitrateStats),
    }));
  },
  clearAutoBitrateStats: () => set({ autoBitrateStats: new Map() }),
}));

export interface MouseMove {
  x: number;
  y: number;
  buttons: number;
}
export interface MouseState {
  mouseX: number;
  mouseY: number;
  mouseMove?: MouseMove;
  setMouseMove: (move?: MouseMove) => void;
  setMousePosition: (x: number, y: number) => void;
  // Virtual cursor position for touchpad mode (in HID coordinates 0-32767)
  virtualCursorX: number;
  virtualCursorY: number;
  setVirtualCursorPosition: (x: number, y: number) => void;
}

export const useMouseStore = create<MouseState>(set => ({
  mouseX: 0,
  mouseY: 0,
  setMouseMove: (move?: MouseMove) => set({ mouseMove: move }),
  setMousePosition: (x: number, y: number) => set({ mouseX: x, mouseY: y }),
  // Initialize virtual cursor to center of HID coordinate space
  virtualCursorX: 16383,
  virtualCursorY: 16383,
  setVirtualCursorPosition: (x: number, y: number) => set({ virtualCursorX: x, virtualCursorY: y }),
}));

export type HdmiStates = "ready" | "no_signal" | "no_lock" | "out_of_range" | "connecting";
export type HdmiErrorStates = Extract<
  VideoState["hdmiState"],
  "no_signal" | "no_lock" | "out_of_range"
>;

export interface HdmiState {
  ready: boolean;
  error?: HdmiErrorStates;
}

export interface VideoState {
  width: number;
  height: number;
  clientWidth: number;
  clientHeight: number;
  setClientSize: (width: number, height: number) => void;
  setSize: (width: number, height: number) => void;
  hdmiState: HdmiStates;
  setHdmiState: (state: { ready: boolean; error?: HdmiErrorStates }) => void;
  /** This client is showing the Chroma444 4:4:4 overlay right now. */
  chroma444Active: boolean;
  setChroma444Active: (active: boolean) => void;
  /** 4:4:4 decoding looks like it is lagging in this browser (a hint only). */
  chroma444Lagging: boolean;
  setChroma444Lagging: (lagging: boolean) => void;
  /** The 1:1 toggle is offered: it is on, or the normal fit doesn't show
   * the stream at one stream pixel per device pixel. */
  canNativeScale: boolean;
  setCanNativeScale: (can: boolean) => void;
}

export const useVideoStore = create<VideoState>(set => ({
  width: 0,
  height: 0,

  clientWidth: 0,
  clientHeight: 0,

  // The video element's client size
  setClientSize: (clientWidth: number, clientHeight: number) => set({ clientWidth, clientHeight }),

  // Resolution
  setSize: (width: number, height: number) => set({ width, height }),

  chroma444Active: false,
  setChroma444Active: (chroma444Active: boolean) => set({ chroma444Active }),
  chroma444Lagging: false,
  setChroma444Lagging: (chroma444Lagging: boolean) => set({ chroma444Lagging }),

  canNativeScale: false,
  setCanNativeScale: (canNativeScale: boolean) => set({ canNativeScale }),

  hdmiState: "connecting",
  setHdmiState: (state: HdmiState) => {
    if (!state) return;
    const { ready, error } = state;

    if (ready) {
      return set({ hdmiState: "ready" });
    } else if (error) {
      return set({ hdmiState: error });
    } else {
      return set({ hdmiState: "connecting" });
    }
  },
}));

// The on-device LCD settings that used to be mirrored here
// (`DisplaySettings`, `DisplayRotation`, `BacklightSettings`,
// `settings.displaySettings`) are device state, not browser state: the
// hardware page reads and writes `Property.display_settings` through
// `@/hooks/useProperty` and uses the generated `DisplaySettings` /
// `Rotation` from `@/api/gen/system_pb`.

export const DEFAULT_RELATIVE_MOUSE_SENSITIVITY = 1;
export const MIN_RELATIVE_MOUSE_SENSITIVITY = 0.5;
export const MAX_RELATIVE_MOUSE_SENSITIVITY = 4;

export const clampRelativeMouseSensitivity = (value: number) =>
  Number.isFinite(value)
    ? Math.max(MIN_RELATIVE_MOUSE_SENSITIVITY, Math.min(MAX_RELATIVE_MOUSE_SENSITIVITY, value))
    : DEFAULT_RELATIVE_MOUSE_SENSITIVITY;

export interface SettingsState {
  isCursorHidden: boolean;
  setCursorVisibility: (enabled: boolean) => void;

  mouseMode: string;
  setMouseMode: (mode: string) => void;

  relativeMouseSensitivity: number;
  setRelativeMouseSensitivity: (value: number) => void;

  debugMode: boolean;
  setDebugMode: (enabled: boolean) => void;

  keyboardLayout: string;
  setKeyboardLayout: (layout: string) => void;

  keyRemap: KeyRemap;
  keyRemapPreset: KeyRemapPreset;
  setKeyRemap: (source: RemappableModifier, target: RemappableModifier) => void;
  setKeyRemapPreset: (preset: KeyRemapPreset, mapping: KeyRemap) => void;

  scrollMode: ScrollMode;
  setScrollMode: (mode: ScrollMode) => void;
  scrollSensitivity: Record<ScrollMode, number>;
  setScrollSensitivity: (mode: ScrollMode, value: number) => void;

  showPressedKeys: boolean;
  setShowPressedKeys: (show: boolean) => void;

  preferredLanguage?: string | null | undefined;
  setPreferredLanguage: (language: string | null) => void;

  /**
   * Which transport `KvmClientProvider` dials.
   *
   * "webrtc" (default) is one peer connection carrying the rpc data
   * channel plus RTP media — closest to what the device has always done,
   * and the only transport that reports RTC stats. "websocket" is
   * /api/ws for the session plus the WebCodecs realtime plane on /api/rt;
   * useful behind proxies that break UDP, and the only option if the
   * browser refuses a peer connection.
   */
  kvmTransport: TransportKind;
  setKvmTransport: (transport: TransportKind) => void;

  /**
   * 1:1 mode: show the video at its native resolution, one stream pixel
   * per device pixel (so no scaling even on HiDPI screens); the video box
   * scrolls when the stream is larger than the viewport.
   */
  nativeScale: boolean;
  setNativeScale: (enabled: boolean) => void;

  /** Keyboard and mouse on the video go to the target only in control mode. */
  controlMode: boolean;
  setControlMode: (enabled: boolean) => void;

  /** Keep the macro line up instead of hiding it after a macro has run. */
  macroBarPinned: boolean;
  setMacroBarPinned: (pinned: boolean) => void;

  /**
   * Root font size in percent (100 = browser default). Nearly every size
   * in the UI is in rem, so this grows text, icons and controls together;
   * applied to <html> by lib/ui-scale.ts. Per browser, like the theme.
   */
  uiScale: UiScale;
  setUiScale: (scale: UiScale) => void;

  /** Text recognition reads a region dragged over the frozen picture, or
   * the whole frame, laid over the picture as selectable text. */
  textRecognitionMode: TextRecognitionMode;
  setTextRecognitionMode: (mode: TextRecognitionMode) => void;

  /** How white the tint over the picture is in overlay mode (0..1). */
  textRecognitionTint: number;
  setTextRecognitionTint: (tint: number) => void;
}

export type TextRecognitionMode = "region" | "overlay";
export const DEFAULT_TEXT_RECOGNITION_TINT = 0.55;

export const UI_SCALES = [75, 100, 125, 150] as const;
export type UiScale = (typeof UI_SCALES)[number];

export const useSettingsStore = create(
  persist<SettingsState>(
    set => ({
      isCursorHidden: false,
      setCursorVisibility: (enabled: boolean) => set({ isCursorHidden: enabled }),

      mouseMode: "absolute",
      setMouseMode: (mode: string) => set({ mouseMode: mode }),

      relativeMouseSensitivity: DEFAULT_RELATIVE_MOUSE_SENSITIVITY,
      setRelativeMouseSensitivity: (value: number) =>
        set({ relativeMouseSensitivity: clampRelativeMouseSensitivity(value) }),

      debugMode: import.meta.env.DEV,
      setDebugMode: (enabled: boolean) => set({ debugMode: enabled }),

      keyboardLayout: "en-US",
      setKeyboardLayout: (layout: string) => set({ keyboardLayout: layout }),

      keyRemap: { ...DEFAULT_KEY_REMAP },
      keyRemapPreset:
        typeof navigator !== "undefined" &&
        detectKeyboardPlatform(navigator.platform, navigator.userAgent) === "mac"
          ? "mac"
          : "pc",
      setKeyRemap: (source, target) =>
        set(state => ({
          keyRemap: normalizeKeyRemap({ ...normalizeKeyRemap(state.keyRemap), [source]: target }),
          keyRemapPreset: "custom",
        })),
      setKeyRemapPreset: (preset, mapping) =>
        set({ keyRemapPreset: preset, keyRemap: normalizeKeyRemap(mapping) }),

      scrollMode: "traditional",
      setScrollMode: mode => set({ scrollMode: mode }),
      scrollSensitivity: { traditional: 1, "high-precision": 1 },
      setScrollSensitivity: (mode, value) =>
        set(state => ({
          scrollSensitivity: {
            ...state.scrollSensitivity,
            [mode]: normalizeScrollSensitivity(value),
          },
        })),

      showPressedKeys: true,
      setShowPressedKeys: (show: boolean) => set({ showPressedKeys: show }),

      preferredLanguage: undefined,
      setPreferredLanguage: (language: string | null) => set({ preferredLanguage: language }),

      kvmTransport: "webrtc",
      setKvmTransport: (transport: TransportKind) => set({ kvmTransport: transport }),

      nativeScale: false,
      setNativeScale: (enabled: boolean) => set({ nativeScale: enabled }),

      controlMode: false,
      setControlMode: (enabled: boolean) => set({ controlMode: enabled }),

      macroBarPinned: false,
      setMacroBarPinned: (pinned: boolean) => set({ macroBarPinned: pinned }),

      uiScale: 100,
      setUiScale: (scale: UiScale) => set({ uiScale: scale }),

      textRecognitionMode: "region",
      setTextRecognitionMode: (mode: TextRecognitionMode) => set({ textRecognitionMode: mode }),
      textRecognitionTint: DEFAULT_TEXT_RECOGNITION_TINT,
      setTextRecognitionTint: (tint: number) =>
        set({
          textRecognitionTint: Number.isFinite(tint)
            ? Math.min(Math.max(tint, 0), 1)
            : DEFAULT_TEXT_RECOGNITION_TINT,
        }),
    }),
    {
      name: "settings",
      storage: createJSONStorage(() => localStorage),
    },
  ),
);

export interface KeyboardLedState {
  num_lock: boolean;
  caps_lock: boolean;
  scroll_lock: boolean;
  compose: boolean;
  kana: boolean;
  shift: boolean; // Optional, as not all keyboards have a shift LED
}

export interface KeysDownState {
  modifier: number;
  keys: number[];
}

export type USBStates = "configured" | "attached" | "not attached" | "suspended" | "addressed";

export interface HidState {
  keyboardLedState: KeyboardLedState;
  setKeyboardLedState: (state: KeyboardLedState) => void;

  keysDownState: KeysDownState;
  setKeysDownState: (state: KeysDownState) => void;

  isVirtualKeyboardEnabled: boolean;
  setVirtualKeyboardEnabled: (enabled: boolean) => void;

  isPasteInProgress: boolean;
  isPastePaused: boolean;
  setPastePaused: (paused: boolean) => void;
  setPasteModeEnabled: (enabled: boolean) => void;

  usbState: USBStates;
  setUsbState: (state: USBStates) => void;
}

export const useHidStore = create<HidState>(set => ({
  keyboardLedState: {
    num_lock: false,
    caps_lock: false,
    scroll_lock: false,
    compose: false,
    kana: false,
    shift: false,
  } as KeyboardLedState,
  setKeyboardLedState: (ledState: KeyboardLedState): void => set({ keyboardLedState: ledState }),

  keysDownState: { modifier: 0, keys: [0, 0, 0, 0, 0, 0] } as KeysDownState,
  setKeysDownState: (state: KeysDownState): void => set({ keysDownState: state }),

  isVirtualKeyboardEnabled: false,
  setVirtualKeyboardEnabled: (enabled: boolean): void => set({ isVirtualKeyboardEnabled: enabled }),

  isPasteInProgress: false,
  isPastePaused: false,
  setPastePaused: (paused: boolean): void => set({ isPastePaused: paused }),
  setPasteModeEnabled: (enabled: boolean): void =>
    set(state => ({ isPasteInProgress: enabled, isPastePaused: enabled && state.isPastePaused })),

  // Add these new properties for USB state
  usbState: "not attached",
  setUsbState: (state: USBStates) => set({ usbState: state }),
}));

export const usePasteStore = create<{
  text: string;
  delay: number;
  setText: (text: string) => void;
  setDelay: (delay: number) => void;
}>(set => ({
  text: "",
  delay: 100,
  setText: text => set({ text }),
  setDelay: delay => set({ delay }),
}));

export type UpdateModalViews =
  "loading" | "updating" | "upToDate" | "updateAvailable" | "updateCompleted" | "error";

export interface OtaState {
  updating: boolean;
  error: string | null;

  metadataFetchedAt: string | null;

  // App update
  appUpdatePending: boolean;

  appDownloadProgress: number;
  appDownloadFinishedAt: string | null;

  appVerificationProgress: number;
  appVerifiedAt: string | null;

  appUpdateProgress: number;
  appUpdatedAt: string | null;

  // System update
  systemUpdatePending: boolean;

  systemDownloadProgress: number;
  systemDownloadFinishedAt: string | null;

  systemVerificationProgress: number;
  systemVerifiedAt: string | null;

  systemUpdateProgress: number;
  systemUpdatedAt: string | null;
}

export interface UpdateState {
  otaState: OtaState;
  setOtaState: (state: OtaState) => void;
  modalView: UpdateModalViews;
  setModalView: (view: UpdateModalViews) => void;
}

export const useUpdateStore = create<UpdateState>(set => ({
  setOtaState: state => set({ otaState: state }),
  otaState: {
    updating: false,
    error: null,
    metadataFetchedAt: null,
    appUpdatePending: false,
    systemUpdatePending: false,
    appDownloadProgress: 0,
    appDownloadFinishedAt: null,
    appVerificationProgress: 0,
    appVerifiedAt: null,
    systemDownloadProgress: 0,
    systemDownloadFinishedAt: null,
    systemVerificationProgress: 0,
    systemVerifiedAt: null,
    appUpdateProgress: 0,
    appUpdatedAt: null,
    systemUpdateProgress: 0,
    systemUpdatedAt: null,
  },

  modalView: "loading",
  setModalView: (view: UpdateModalViews) => set({ modalView: view }),
}));

// `UsbConfigState` and `useUsbConfigModalStore` lived here; the USB identity
// and the gadget-function toggles are one message now
// (`Property.usb_config`, generated in `@/api/gen/usb_pb`) and
// `UsbInfoSetting` owns the string⇄uint32 edge.

export type LocalAuthModalViews = "createPassword" | "deletePassword" | "updatePassword";

export interface LocalAuthModalState {
  modalView: LocalAuthModalViews;
  setModalView: (view: LocalAuthModalViews) => void;
}

export const useLocalAuthModalStore = create<LocalAuthModalState>(set => ({
  modalView: "createPassword",
  setModalView: (view: LocalAuthModalViews) => set({ modalView: view }),
}));

export interface DeviceState {
  prodServerUrl: string | null;
  appVersion: string | null;
  systemVersion: string | null;
  deviceId: string | null;

  setAppVersion: (version: string) => void;
  setSystemVersion: (version: string) => void;
  setDeviceId: (id: string) => void;
  setProdServerUrl: (url: string) => void;
}

export const useDeviceStore = create<DeviceState>(set => ({
  appVersion: null,
  systemVersion: null,
  deviceId: null,
  prodServerUrl: null,

  setAppVersion: (version: string) => set({ appVersion: version }),
  setSystemVersion: (version: string) => set({ systemVersion: version }),
  setDeviceId: (id: string) => set({ deviceId: id }),
  setProdServerUrl: (url: string) => set({ prodServerUrl: url }),
}));

// The network/WLAN state that used to live here (`useNetworkStateStore`,
// `NetworkSettings`, `DhcpLease`, `IPv6Address`, `WlanState`, and the
// IPv4/IPv6/mDNS/LLDP/TimeSync/sharing string unions) is gone: the network
// and WLAN pages read `Property.network_config`, `Property.ethernet_state`,
// `Property.wlan_config`, `Property.wlan_scan_state` and
// `Property.wpa_state` through `@/hooks/useProperty` and use the generated
// types from `@/api/gen/network_pb` / `wlan_pb` directly.

// Macros live as JSON files under `macros/` in the device file
// store. `useMacros` follows that listing and `files_changed`.

// Tailscale command state
export interface TailscaleCommandState {
  isRunning: boolean;
  pid: number | null;
  output: string;
  exitCode: number | null;
  // Actions
  startCommand: (pid: number) => void;
  appendOutput: (output: string) => void;
  setExitCode: (code: number) => void;
  reset: () => void;
}

export const useTailscaleCommandStore = create<TailscaleCommandState>(set => ({
  isRunning: false,
  pid: null,
  output: "",
  exitCode: null,

  startCommand: (pid: number) => set({ isRunning: true, pid, output: "", exitCode: null }),

  appendOutput: (output: string) => set(state => ({ output: state.output + output })),

  setExitCode: (code: number) => set({ isRunning: false, exitCode: code }),

  reset: () => set({ isRunning: false, pid: null, output: "", exitCode: null }),
}));

// Key name as it appears in `keys` from keyboardMappings, or "None" for empty slot.
export type KeyTapperSlot = string;

export interface PendingMacroActivity {
  kind: "paste" | "keyTapper" | "macro";
  name: string;
}

interface MacroActivityState {
  current: MacroEvent | null;
  pasteProgress: { executionId: string; current: number; total: number } | null;
  pending: PendingMacroActivity | null;
  localRun: (PendingMacroActivity & { executionId: string }) | null;
  startedAt: number;
  pausedAt: number | null;
  pausedMs: number;
  apply: (event: MacroEvent) => void;
  clear: () => void;
}

export const useMacroActivityStore = create<MacroActivityState>(set => ({
  current: null,
  pasteProgress: null,
  pending: null,
  localRun: null,
  startedAt: 0,
  pausedAt: null,
  pausedMs: 0,
  apply: event =>
    set(state => {
      // Private print reports carry counts, not playback state transitions.
      if (event.message !== undefined) {
        if (
          !event.paste ||
          event.curStep === undefined ||
          event.allStep === undefined ||
          event.allStep <= 0
        )
          return {};
        return {
          pasteProgress: {
            executionId: event.executionId,
            current: event.curStep,
            total: event.allStep,
          },
        };
      }
      const active = [
        MacroPhase.STARTED,
        MacroPhase.PROGRESS,
        MacroPhase.PAUSED,
        MacroPhase.RESUMED,
      ].includes(event.phase);
      if (!active)
        return state.current?.executionId === event.executionId
          ? { current: null, pasteProgress: null }
          : {};
      const now = Date.now();
      const fresh = state.current?.executionId !== event.executionId;
      const paused = event.phase === MacroPhase.PAUSED;
      return {
        current: event,
        pasteProgress:
          state.pasteProgress?.executionId === event.executionId ? state.pasteProgress : null,
        startedAt: fresh ? now : state.startedAt,
        pausedAt: paused ? (fresh ? now : (state.pausedAt ?? now)) : null,
        pausedMs: fresh
          ? 0
          : state.pausedMs + (!paused && state.pausedAt !== null ? now - state.pausedAt : 0),
      };
    }),
  clear: () =>
    set({
      current: null,
      pasteProgress: null,
      pending: null,
      localRun: null,
      startedAt: 0,
      pausedAt: null,
      pausedMs: 0,
    }),
}));

export interface KeyTapperState {
  isActive: boolean;
  executionId: string | null;
  isPaused: boolean;
  isPending: boolean;
  pausedAt: number | null;
  pausedMs: number;
  setPaused: (paused: boolean) => void;
  key1: KeyTapperSlot;
  key2: KeyTapperSlot;
  key3: KeyTapperSlot;
  intervalMs: number;
  autoStopSec: number;
  startedAt: number | null;
  setKey1: (k: KeyTapperSlot) => void;
  setKey2: (k: KeyTapperSlot) => void;
  setKey3: (k: KeyTapperSlot) => void;
  setIntervalMs: (ms: number) => void;
  setAutoStopSec: (s: number) => void;
  setActive: (active: boolean) => void;
}

export const useKeyTapperStore = create<KeyTapperState>(set => ({
  isActive: false,
  executionId: null,
  isPaused: false,
  isPending: false,
  pausedAt: null,
  pausedMs: 0,
  setPaused: paused =>
    set(state => {
      if (paused === state.isPaused) return state;
      return {
        isPaused: paused,
        pausedAt: paused ? Date.now() : null,
        pausedMs:
          state.pausedMs + (!paused && state.pausedAt !== null ? Date.now() - state.pausedAt : 0),
      };
    }),
  key1: "None",
  key2: "F2",
  key3: "None",
  intervalMs: 300,
  autoStopSec: 60,
  startedAt: null,
  setKey1: k => set({ key1: k }),
  setKey2: k => set({ key2: k }),
  setKey3: k => set({ key3: k }),
  setIntervalMs: ms => set({ intervalMs: ms }),
  setAutoStopSec: s => set({ autoStopSec: s }),
  setActive: active =>
    set({
      isActive: active,
      startedAt: active ? Date.now() : null,
      executionId: null,
      isPaused: false,
      isPending: false,
      pausedAt: null,
      pausedMs: 0,
    }),
}));
