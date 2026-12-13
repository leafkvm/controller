import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Dialog, DialogBackdrop, DialogPanel } from "@headlessui/react";
import { Outlet, Navigate, useLocation, useOutlet, useSearchParams } from "react-router";
import { FocusTrap } from "focus-trap-react";
import { motion, AnimatePresence } from "framer-motion";
import { useTranslation } from "react-i18next";

import { DEVICE_API } from "@/ui.config";
import { VideoInputError } from "@/api/gen/video_pb";
import { cx } from "@/tv";
import notifications from "@/notifications";
import {
  KeysDownState,
  OtaState,
  USBStates,
  useDeviceStore,
  useHidStore,
  useRTCStore,
  useSettingsStore,
  useTailscaleCommandStore,
  useUiStore,
  useUpdateStore,
  useVideoStore,
} from "@/hooks/stores";
import { useKvmAccess, useKvmConnection, useSessionGeneration } from "@/hooks/useKvmClient";
import { setProperty, useKvmEvent, useProperty } from "@/hooks/useProperty";
import { useKvmClientContext } from "@/providers/KvmClientContext";
import { KvmClientProvider } from "@/providers/KvmClientProvider";
import WebRTCVideo from "@components/WebRTCVideo";
import ConnectionStatsSidebar from "@/components/sidebar/connectionStats";
import UpdateInProgressStatusCard from "@/components/UpdateInProgressStatusCard";
import Terminal from "@components/Terminal";
import Modal from "@/components/Modal";
import KvmAuthOverlay from "@/components/KvmAuthOverlay";
import MediaBusyConfirm from "@/components/MediaBusyConfirm";
import OcrInstallPrompt from "@/components/OcrInstallPrompt";
import {
  ConnectionFailedOverlay,
  LoadingConnectionOverlay,
  PeerConnectionDisconnectedOverlay,
} from "@/components/VideoOverlay";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { useTextRecognition } from "@/hooks/useTextRecognition";
import { FeatureFlagProvider } from "@/providers/FeatureFlagProvider";
import { LOCAL_STORAGE_I18N_KEY } from "@/i18n";

const HDMI_ERROR_BY_CODE = {
  [VideoInputError.NO_SIGNAL]: "no_signal",
  [VideoInputError.NO_LOCK]: "no_lock",
  [VideoInputError.OUT_OF_RANGE]: "out_of_range",
} as const;

export interface DeviceRouteOutletContext {
  /** Historically re-created the peer connection; now asks the provider to
   * dial again with a fresh retry budget. */
  setupPeerConnection: () => Promise<void>;
}

export default function KvmIdRoute() {
  return (
    <KvmClientProvider baseUrl={DEVICE_API}>
      <DeviceSession />
    </KvmClientProvider>
  );
}

function DeviceSession() {
  const { sidebarView, setSidebarView, disableVideoFocusTrap, terminalType } = useUiStore();
  // Its panel's text has to take focus to be selected and copied.
  const textRecognition = useTextRecognition(state => state.phase !== "off");
  const [queryParams] = useSearchParams();
  const location = useLocation();
  const { navigateTo, getPath } = useDeviceUiNavigation();
  const { t, i18n } = useTranslation();

  const { hasToken, retry } = useKvmClientContext();
  const { tier, canControl, canAdmin } = useKvmAccess();
  const matchesRoute = (path: string) =>
    location.pathname === getPath(path) || location.pathname.startsWith(`${getPath(path)}/`);
  const restrictedRoute =
    (!canAdmin && ["/settings", "/setup", "/vpn"].some(matchesRoute)) ||
    (!canControl && matchesRoute("/mount"));
  const status = useKvmConnection(state => state.status);
  const statusMessage = useKvmConnection(state => state.message);
  const generation = useSessionGeneration();

  const { otaState, setOtaState, setModalView } = useUpdateStore();
  const { setHdmiState } = useVideoStore();
  const { setKeyboardLedState, setKeysDownState, setUsbState } = useHidStore();
  const { appVersion, setAppVersion, setSystemVersion, setDeviceId, setProdServerUrl } =
    useDeviceStore();
  const setPreferredLanguage = useSettingsStore(state => state.setPreferredLanguage);
  const {
    pid: tailscaleCommandPid,
    appendOutput: appendTailscaleOutput,
    setExitCode: setTailscaleExitCode,
  } = useTailscaleCommandStore();

  const clearInboundRtpStats = useRTCStore(state => state.clearInboundRtpStats);
  const clearCandidatePairStats = useRTCStore(state => state.clearCandidatePairStats);
  const clearWsStats = useRTCStore(state => state.clearWsStats);
  const clearAutoBitrateStats = useRTCStore(state => state.clearAutoBitrateStats);

  // --------------------------------------------------------------------
  // Properties -> legacy stores
  //
  // Every one of these used to be a server->client JSON-RPC "request"
  // handled by onJsonRpcRequest, or a poll. They are pushed properties
  // now: the on-connect burst seeds them and each change re-pushes.
  // (`otherSessionConnected` and `bweEstimate` are obsolete — sessions
  // are concurrent, and bandwidth telemetry is not in this protocol.)
  // --------------------------------------------------------------------

  const keyboardLedState = useProperty("keyboardLedState");
  useEffect(() => {
    if (!keyboardLedState) return;
    setKeyboardLedState({
      num_lock: keyboardLedState.numLock,
      caps_lock: keyboardLedState.capsLock,
      scroll_lock: keyboardLedState.scrollLock,
      compose: keyboardLedState.compose,
      kana: keyboardLedState.kana,
      // The proto has no shift LED; nothing ever reported one.
      shift: false,
    });
  }, [keyboardLedState, setKeyboardLedState]);

  const keysDownState = useProperty("keysDownState");
  useEffect(() => {
    if (!keysDownState) return;
    const state: KeysDownState = {
      modifier: keysDownState.modifier,
      keys: Array.from(keysDownState.keys),
    };
    setKeysDownState(state);
  }, [keysDownState, setKeysDownState]);

  const usbState = useProperty("usbState");
  useEffect(() => {
    if (!usbState) return;
    setUsbState(usbState.state as USBStates);
  }, [usbState, setUsbState]);

  const videoInputState = useProperty("videoInputState");
  useEffect(() => {
    if (!videoInputState) return;
    setHdmiState({
      ready: videoInputState.ready,
      error: HDMI_ERROR_BY_CODE[videoInputState.error as keyof typeof HDMI_ERROR_BY_CODE],
    });
  }, [videoInputState, setHdmiState]);

  // `ethernet_state`, `wlan_state`, `wpa_state` and `wlan_scan_state` are
  // consumed directly by the network/WLAN settings pages through
  // `useProperty`; nothing has to be mirrored into a store here.

  // OTA. `updating` is `running` in the proto; the download/write halves
  // carry byte counts rather than the old flat percentages, so only the
  // fields the update UI actually keys off are mapped here.
  const otaProperty = useProperty("otaState");
  // Whether this page saw the update running, for its outcome once it stops.
  const hasUpdated = useRef(false);
  useEffect(() => {
    if (!otaProperty) return;
    const download = otaProperty.download;
    const write = otaProperty.write;
    const downloadProgress = download?.progress?.total
      ? Number(download.progress.received) / Number(download.progress.total)
      : download?.done
        ? 1
        : 0;

    const next: OtaState = {
      ...useUpdateStore.getState().otaState,
      updating: otaProperty.running,
      error: otaProperty.error ?? null,
      systemDownloadProgress: downloadProgress,
      systemDownloadFinishedAt: download?.done ? new Date().toISOString() : null,
      systemUpdateProgress: write?.done ? 1 : 0,
      systemUpdatedAt: write?.successful ? new Date().toISOString() : null,
      systemUpdatePending: otaProperty.running,
    };
    setOtaState(next);

    if (next.updating) {
      hasUpdated.current = true;
      return;
    }
    if (!hasUpdated.current) return;
    hasUpdated.current = false;
    if (next.error) {
      setModalView("error");
      navigateTo("/settings/update");
      return;
    }
    const currentUrl = new URL(window.location.href);
    currentUrl.search = "";
    currentUrl.searchParams.set("updateSuccess", "true");
    window.location.href = currentUrl.toString();
  }, [otaProperty, setOtaState, setModalView, navigateTo]);

  // Device identity + versions (was getDeviceID / getUpdateStatus).
  const deviceInfo = useProperty("deviceInfo");
  useEffect(() => {
    if (deviceInfo) setDeviceId(deviceInfo.deviceId);
  }, [deviceInfo, setDeviceId]);

  const updateStatus = useProperty("updateStatus");
  useEffect(() => {
    if (!updateStatus) return;
    if (updateStatus.error) {
      notifications.error(`Failed to get device version: ${updateStatus.error}`);
    }
    if (updateStatus.local) {
      setAppVersion(updateStatus.local.appVersion);
      setSystemVersion(updateStatus.local.systemVersion);
    }
    setProdServerUrl(updateStatus.prodServerUrl.replace(/\/$/, ""));
  }, [updateStatus, setAppVersion, setSystemVersion, setProdServerUrl]);

  // --------------------------------------------------------------------
  // Events
  // --------------------------------------------------------------------

  // `Event.wpa_event` needs no handler here: scan progress is
  // `Property.wlan_scan_state.scanning`, the association state is
  // `Property.wpa_state`, and the WLAN settings page reports failed connects.

  useKvmEvent("tailscaleCommandEvent", event => {
    if (event.pid !== tailscaleCommandPid) return;
    if (event.event.case === "output") {
      appendTailscaleOutput(event.event.value);
    } else if (event.event.case === "exit") {
      // exit_code is optional: unset means killed by a signal.
      setTailscaleExitCode(event.event.value.exitCode ?? -1);
    }
  });

  // --------------------------------------------------------------------
  // Audio playback support: is the source sending audio?
  //
  // `audio_sample_rate_hz` follows the live signal and can fall back to 0 in
  // a gap, so playback stays offered once audio was seen, until the video
  // signal itself drops. State adjusted during render, not in an effect.
  // --------------------------------------------------------------------

  const [audioPlaybackAllowed, setAudioPlaybackAllowed] = useState(false);
  const signalPresent = videoInputState?.ready ?? false;
  const audioPresent = (videoInputState?.audioSampleRateHz ?? 0) > 0;
  const audioAllowedNow = signalPresent && (audioPlaybackAllowed || audioPresent);
  if (audioAllowedNow !== audioPlaybackAllowed) setAudioPlaybackAllowed(audioAllowedNow);

  // --------------------------------------------------------------------
  // Session-scoped writes and reads
  // --------------------------------------------------------------------

  // Language: read the property, and tell the device which language this
  // browser is actually showing (only while the user has no explicit
  // preference).
  const language = useProperty("language");
  const reportedLanguage = useRef<{ generation: number; language: string } | null>(null);
  useEffect(() => {
    if (!language) return;
    const pref = language.preferredLanguage ?? null;
    setPreferredLanguage(pref);

    if (pref) {
      reportedLanguage.current = null;
      void i18n.changeLanguage(pref).catch(err => {
        console.error("Failed to change language", err);
      });
      return;
    }

    // Auto-detect first, then report the resolved browser language so we
    // never write back the previous manual language as last_webpage_language.
    let cancelled = false;
    localStorage.removeItem(LOCAL_STORAGE_I18N_KEY);
    void i18n
      .changeLanguage()
      .then(() => {
        if (cancelled) return;
        const resolved = i18n.resolvedLanguage;
        if (!canAdmin || generation === 0 || !resolved) return;
        if (
          reportedLanguage.current?.generation === generation &&
          reportedLanguage.current.language === resolved
        ) {
          return;
        }
        // Report local changes once; another viewer's report must not cause
        // this browser to write its language back and start a feedback loop.
        reportedLanguage.current = { generation, language: resolved };
        if (resolved === language.lastWebpageLanguage) return;
        // Read-modify-write: `Language` also carries preferred_language, and
        // set_property replaces the whole message.
        void setProperty("language", { lastWebpageLanguage: resolved }, { quiet: true });
      })
      .catch(err => {
        console.error("Failed to auto detect language", err);
      });

    return () => {
      cancelled = true;
    };
  }, [canAdmin, generation, language, setPreferredLanguage, i18n]);

  // The mouse mode (this browser's) sends to one USB function: when that
  // one is turned off and the other is on, switch, rather than have the
  // pointer silently do nothing.
  const usbConfig = useProperty("usbConfig");
  const mouseMode = useSettingsStore(state => state.mouseMode);
  const setMouseMode = useSettingsStore(state => state.setMouseMode);
  useEffect(() => {
    if (!usbConfig) return;
    if (mouseMode === "absolute" && !usbConfig.absoluteMouse && usbConfig.relativeMouse) {
      setMouseMode("relative");
    } else if (mouseMode === "relative" && !usbConfig.relativeMouse && usbConfig.absoluteMouse) {
      setMouseMode("absolute");
    }
  }, [usbConfig, mouseMode, setMouseMode]);

  // First use: a device whose timezone was never set (unset, run as UTC;
  // an explicit "UTC" is a choice and stays) takes this browser's zone.
  // The server never picks a zone itself. Being unset is the guard: the
  // pushed new value ends it. Wait for "connected": the on-connect burst
  // arrives before setProperty can send.
  const timezoneConfig = useProperty("timezoneConfig");
  useEffect(() => {
    if (!canAdmin || status !== "connected" || !timezoneConfig) return;
    if (timezoneConfig.timezone !== undefined) return;
    const browserTimezone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (!browserTimezone) return;
    void setProperty("timezoneConfig", { timezone: browserTimezone }, { quiet: true }).then(
      outcome => {
        if (!outcome.ok)
          console.warn("Failed to set the browser's timezone on the device", outcome.error);
      },
    );
  }, [canAdmin, status, timezoneConfig]);

  // Drop transport telemetry from the previous session.
  useEffect(() => {
    if (generation === 0) return;
    clearInboundRtpStats();
    clearCandidatePairStats();
    clearWsStats();
    clearAutoBitrateStats();
  }, [
    generation,
    clearInboundRtpStats,
    clearCandidatePairStats,
    clearWsStats,
    clearAutoBitrateStats,
  ]);

  useEffect(() => {
    return () => {
      setSidebarView(null);
    };
  }, [setSidebarView]);

  useEffect(() => {
    if (queryParams.get("updateSuccess")) {
      navigateTo("/settings/update", { state: { updateSuccess: true } });
    }
  }, [navigateTo, queryParams]);

  // The sign-in overlay belongs to the device home view. Close any nested
  // route before showing it when no token is available or a stored token is
  // rejected, otherwise a settings/mount modal can obscure the login UI.
  useEffect(() => {
    if (location.pathname === "/") return;
    if (!hasToken || status === "unauthenticated") {
      navigateTo("/", { replace: true });
    }
  }, [hasToken, location.pathname, navigateTo, status]);

  // --------------------------------------------------------------------
  // Outlet + overlays
  // --------------------------------------------------------------------

  const outlet = useOutlet();
  const onModalClose = useCallback(() => {
    navigateTo("/");
  }, [navigateTo]);

  const setupPeerConnection = useCallback(async () => {
    retry();
  }, [retry]);

  const outletContext: DeviceRouteOutletContext = {
    setupPeerConnection,
  };

  const ConnectionStatusElement = useMemo(() => {
    switch (status) {
      case "connected":
        return null;
      case "unauthenticated":
        return <KvmAuthOverlay />;
      case "failed":
        return <ConnectionFailedOverlay show={true} setupPeerConnection={setupPeerConnection} />;
      case "reconnecting":
        return <PeerConnectionDisconnectedOverlay show={true} />;
      default:
        return (
          <LoadingConnectionOverlay
            show={true}
            text={statusMessage || t("ConnectionState.Connecting")}
          />
        );
    }
  }, [status, statusMessage, setupPeerConnection, t]);

  return (
    <FeatureFlagProvider appVersion={appVersion}>
      {!outlet && otaState.updating && (
        <AnimatePresence>
          <motion.div
            className="pointer-events-none fixed inset-0 top-16 z-10 mx-auto flex h-full w-full max-w-xl translate-y-8 items-start justify-center"
            initial={{ opacity: 0, y: -20 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: -20 }}
            transition={{ duration: 0.3, ease: "easeInOut" }}
          >
            <UpdateInProgressStatusCard />
          </motion.div>
        </AnimatePresence>
      )}
      <div className="relative h-full">
        <FocusTrap
          paused={
            disableVideoFocusTrap || terminalType !== "none" || !canControl || textRecognition
          }
          focusTrapOptions={{
            allowOutsideClick: true,
            escapeDeactivates: false,
            fallbackFocus: "#videoFocusTrap",
          }}
        >
          <div className="absolute top-0">
            <button className="absolute top-0" tabIndex={-1} id="videoFocusTrap" />
          </div>
        </FocusTrap>

        <div className="relative flex h-full w-full overflow-hidden select-none">
          <WebRTCVideo
            connectionStatusOverlay={ConnectionStatusElement}
            audioPlaybackAllowed={audioPlaybackAllowed}
          />
          <SidebarContainer sidebarView={sidebarView} />
        </div>
      </div>

      {/* The terminal stays mounted and slides off-screen while hidden; it
          opens its stream (terminal.proto) only while `terminalType` selects
          it. */}
      {canAdmin && <Terminal title="KVM Terminal" />}

      <div
        className="z-50"
        onClick={e => e.stopPropagation()}
        onMouseUp={e => e.stopPropagation()}
        onMouseDown={e => e.stopPropagation()}
        onKeyUp={e => e.stopPropagation()}
        onKeyDown={e => {
          e.stopPropagation();
          if (e.key === "Escape") navigateTo("/");
        }}
      >
        <Modal open={outlet !== null} onClose={onModalClose}>
          {restrictedRoute ? (
            tier === null ? null : (
              <Navigate to={getPath("/")} replace />
            )
          ) : (
            <Outlet context={outletContext} />
          )}
        </Modal>
        {canControl && <MediaBusyConfirm />}
        <OcrInstallPrompt />
      </div>
    </FeatureFlagProvider>
  );
}

interface SidebarContainerProps {
  readonly sidebarView: string | null;
}

function SidebarContainer(props: SidebarContainerProps) {
  const { sidebarView } = props;
  const { setSidebarView } = useUiStore();
  const isConnectionStatsOpen = sidebarView === "connection-stats";
  // The bottom-sheet variant is only relevant on small screens. On md+ the
  // Headless-UI Dialog's FocusTrap fires onClose immediately when there is
  // no focusable element behind `md:hidden`, which races with the desktop
  // sidebar opening. Track viewport width so we only mount the Dialog when
  // it would actually be visible.
  const [isMobile, setIsMobile] = useState(false);
  useEffect(() => {
    if (typeof window === "undefined") return;
    const mql = window.matchMedia("(max-width: 767px)");
    const update = () => setIsMobile(mql.matches);
    update();
    mql.addEventListener("change", update);
    return () => mql.removeEventListener("change", update);
  }, []);

  return (
    <>
      <div
        className={cx(
          "hidden shrink-0 border-l border-l-slate-800/20 transition-all duration-500 ease-in-out md:flex dark:border-l-slate-300/20",
          { "border-x-transparent": !isConnectionStatsOpen },
        )}
        style={{ width: isConnectionStatsOpen ? "493px" : 0 }}
      >
        <div className="relative w-[30.8125rem] shrink-0">
          <AnimatePresence>
            {isConnectionStatsOpen && (
              <motion.div
                className="absolute inset-0"
                initial={{ opacity: 0 }}
                animate={{ opacity: 1 }}
                exit={{ opacity: 0 }}
                transition={{
                  duration: 0.5,
                  ease: "easeInOut",
                }}
              >
                <ConnectionStatsSidebar />
              </motion.div>
            )}
          </AnimatePresence>
        </div>
      </div>

      <Dialog
        open={isMobile && isConnectionStatsOpen}
        onClose={() => setSidebarView(null)}
        className="relative z-20 md:hidden"
      >
        <DialogBackdrop
          transition
          className="fixed inset-0 bg-gray-500/75 transition-opacity data-closed:opacity-0 data-enter:duration-300 data-leave:duration-200 data-enter:ease-out data-leave:ease-in dark:bg-slate-900/90"
        />
        <div className="fixed inset-x-0 bottom-0 z-20 md:hidden">
          <div className="flex items-end justify-center">
            <DialogPanel
              transition
              className="w-full transform transition-all data-closed:translate-y-full data-closed:opacity-0 data-enter:duration-300 data-leave:duration-200 data-enter:ease-out data-leave:ease-in"
            >
              <ConnectionStatsSidebar variant="sheet" />
            </DialogPanel>
          </div>
        </div>
      </Dialog>
    </>
  );
}
