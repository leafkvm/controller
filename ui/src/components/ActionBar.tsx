import {
  LuCommand,
  LuHardDrive,
  LuLogOut,
  LuMaximize,
  LuMousePointerBan,
  LuMousePointerClick,
  LuRatio,
  LuRepeat,
  LuSettings,
  LuVolume2,
  LuVolumeOff,
  LuClipboardPaste,
  LuKeyboard,
  LuCamera,
  LuCopy,
  LuDownload,
  LuScanText,
} from "react-icons/lu";
import { Popover, PopoverButton, PopoverPanel } from "@headlessui/react";
import { Fragment, useCallback, useRef } from "react";
import { CommandLineIcon, EllipsisHorizontalIcon } from "@heroicons/react/20/solid";
import { useTranslation } from "react-i18next";

import { Button } from "@components/Button";
import {
  useHidStore,
  useKeyTapperStore,
  useMacroActivityStore,
  useSettingsStore,
  useUiStore,
  useVideoStore,
} from "@/hooks/stores";
import { requestValue, useKvmAccess } from "@/hooks/useKvmClient";
import { ScreenshotFormat } from "@/api/gen/system_pb";
import { downloadImage } from "@/lib/download";
import notifications from "@/notifications";
import { useAudioPlayback } from "@/hooks/useAudioPlayback";
import { useProperty } from "@/hooks/useProperty";
import { driveStatus, useHeldBusy } from "@/hooks/useVirtualMedia";
import Container from "@components/Container";
import { cx } from "@/tv";
import { DottedIcon } from "@/components/DottedIcon";
import PasteModal from "@/components/popovers/PasteModal";
import WakeOnLanModal from "@/components/popovers/WakeOnLan/Index";
import MountPopopover from "@/components/popovers/MountPopover";
import KeyTapperPopover from "@/components/popovers/KeyTapperPopover";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { useKvmClientContext } from "@/providers/KvmClientContext";
import {
  exitTextRecognition,
  startTextRecognition,
  useTextRecognition,
} from "@/hooks/useTextRecognition";

const SCREENSHOT_EXT = {
  [ScreenshotFormat.JPEG]: "jpeg",
  [ScreenshotFormat.PNG]: "png",
} as const;

/** Whether this browser can put an image on the clipboard (as PNG, the
 * one image type all of them write; the API needs a secure context). */
function canCopyImage(): boolean {
  return typeof ClipboardItem !== "undefined" && !!navigator.clipboard?.write;
}

/** Clipboards take PNG only: a JPEG (small, quick to fetch) is decoded
 * here and its pixels written as PNG. */
async function toPngBlob(image: Uint8Array, format: ScreenshotFormat): Promise<Blob> {
  const blob = new Blob([image.slice() as BufferSource], {
    type: `image/${SCREENSHOT_EXT[format]}`,
  });
  if (format === ScreenshotFormat.PNG) return blob;
  const bitmap = await createImageBitmap(blob);
  const canvas = document.createElement("canvas");
  canvas.width = bitmap.width;
  canvas.height = bitmap.height;
  canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
  bitmap.close();
  return new Promise((resolve, reject) =>
    canvas.toBlob(
      png => (png ? resolve(png) : reject(new Error("PNG encode failed"))),
      "image/png",
    ),
  );
}

const GROUP_DIVIDER = "h-4 w-px bg-slate-300 dark:bg-slate-600";
// A gap under the button keeps its open highlight visible beside the panel.
const PANEL_ANCHOR = { to: "bottom start", gap: "0.25rem" } as const;

export default function Actionbar({
  requestFullscreen,
  audioPlaybackAllowed,
}: {
  requestFullscreen: () => Promise<void>;
  audioPlaybackAllowed: boolean;
}) {
  const { t } = useTranslation();
  const { navigateTo } = useDeviceUiNavigation();
  const { isVirtualKeyboardEnabled, setVirtualKeyboardEnabled, isPasteInProgress } = useHidStore();
  const { setDisableVideoFocusTrap, terminalType, setTerminalType } = useUiStore();
  const { canControl, canAdmin } = useKvmAccess();
  const { hasToken, signOut } = useKvmClientContext();
  const keyTapperActive = useKeyTapperStore(state => state.isActive);
  const nativeScale = useSettingsStore(state => state.nativeScale);
  const setNativeScale = useSettingsStore(state => state.setNativeScale);
  const canNativeScale = useVideoStore(state => state.canNativeScale);
  const controlMode = useSettingsStore(state => state.controlMode);
  const setControlMode = useSettingsStore(state => state.setControlMode);
  const controlFlashing = useUiStore(state => state.controlFlashing);
  const macroBarOpen = useUiStore(state => state.macroBarOpen);
  const setMacroBarOpen = useUiStore(state => state.setMacroBarOpen);
  const macroBarPinned = useSettingsStore(state => state.macroBarPinned);
  const setMacroBarPinned = useSettingsStore(state => state.setMacroBarPinned);
  const macroRunning = useMacroActivityStore(state => state.current !== null);
  const {
    audioRef,
    muted,
    status: audioStatus,
    toggle: toggleAudio,
  } = useAudioPlayback(audioPlaybackAllowed);

  const signalPresent = useProperty("videoInputState")?.ready ?? false;
  const textRecognition = useTextRecognition(state => state.phase !== "off");
  const virtualMedia = useProperty("virtualMediaState");
  const virtualMediaStatus = driveStatus(virtualMedia);
  const virtualMediaBusy = useHeldBusy(
    virtualMediaStatus === "inserted" && (virtualMedia?.busy ?? false),
  );

  // This is the only way to get a reliable state change for the popover
  // at time of writing this there is no mount, or unmount event for the popover
  const openPopoverIds = useRef<Set<string>>(new Set());

  const keepPopoverInteractionActive = useCallback(() => {
    setDisableVideoFocusTrap(true);
  }, [setDisableVideoFocusTrap]);

  const popoverInteractionHandlers = {
    onPointerDownCapture: keepPopoverInteractionActive,
    onMouseDownCapture: keepPopoverInteractionActive,
    onClickCapture: keepPopoverInteractionActive,
    onFocusCapture: keepPopoverInteractionActive,
  };

  const checkIfStateChanged = useCallback(
    (name: string, open: boolean) => {
      const wasOpen = openPopoverIds.current.has(name);
      if (open === wasOpen) return;

      if (open) {
        openPopoverIds.current.add(name);
        setTimeout(() => {
          setDisableVideoFocusTrap(true);
        }, 0);
      } else {
        openPopoverIds.current.delete(name);
        setTimeout(() => {
          if (openPopoverIds.current.size === 0) {
            setDisableVideoFocusTrap(false);
          }
        }, 0);
      }
    },
    [setDisableVideoFocusTrap],
  );

  /** Icon only on the bar; the text stays where there is room for it, in menus. */
  const labelled = (fullWidth: boolean, label: string) =>
    fullWidth
      ? ({ theme: "light", text: label } as const)
      : ({ theme: "toolbar", "aria-label": label } as const);

  const renderWebTerminalButton = (fullWidth = false, textAlign: "left" | "center" = "center") => (
    <div title={t("Web Terminal")} className={cx({ "w-full": fullWidth })}>
      <Button
        size="BAR"
        {...labelled(fullWidth, t("Web Terminal"))}
        fullWidth={fullWidth}
        textAlign={textAlign}
        theme={fullWidth ? (terminalType === "kvm" ? "primary" : "light") : "toolbar"}
        aria-pressed={terminalType === "kvm"}
        LeadingIcon={({ className }) => <CommandLineIcon className={className} />}
        onClick={() => setTerminalType(terminalType === "kvm" ? "none" : "kvm")}
      />
    </div>
  );

  const renderPasteButton = (fullWidth = false, textAlign: "left" | "center" = "center") => (
    <Popover title={t("Paste text")}>
      <PopoverButton as={Fragment}>
        <Button
          size="BAR"
          {...labelled(fullWidth, t("Paste text"))}
          fullWidth={fullWidth}
          textAlign={textAlign}
          LeadingIcon={({ className }) => (
            <DottedIcon dotClass={isPasteInProgress ? "bg-blue-700" : undefined}>
              <LuClipboardPaste className={className} />
            </DottedIcon>
          )}
          onClick={() => {
            setDisableVideoFocusTrap(true);
          }}
        />
      </PopoverButton>
      <PopoverPanel
        anchor={PANEL_ANCHOR}
        transition
        {...popoverInteractionHandlers}
        className={cx(
          "z-10 flex w-105 origin-top flex-col overflow-visible!",
          "flex origin-top flex-col transition duration-300 ease-out data-closed:translate-y-8 data-closed:opacity-0",
        )}
      >
        {({ open }) => {
          checkIfStateChanged("paste", open);
          return (
            <div className="mx-auto w-full max-w-xl" {...popoverInteractionHandlers}>
              <PasteModal />
            </div>
          );
        }}
      </PopoverPanel>
    </Popover>
  );

  const renderVirtualMediaButton = (fullWidth = false, textAlign: "left" | "center" = "center") => (
    <div title={t("Virtual Media")} className={cx("relative", { "w-full": fullWidth })}>
      <Popover>
        <PopoverButton as={Fragment}>
          <Button
            size="BAR"
            {...labelled(fullWidth, t("Virtual Media"))}
            fullWidth={fullWidth}
            textAlign={textAlign}
            LeadingIcon={({ className }) => (
              // Solid: inserted (amber while the target uses it);
              // hollow: selected but ejected.
              <DottedIcon
                dotClass={
                  virtualMediaStatus === "empty"
                    ? undefined
                    : virtualMediaStatus === "ejected"
                      ? "border border-blue-700 bg-white dark:border-blue-400 dark:bg-slate-900"
                      : virtualMediaBusy
                        ? "bg-amber-500"
                        : "bg-blue-700"
                }
              >
                <LuHardDrive className={className} />
              </DottedIcon>
            )}
            onClick={() => {
              setDisableVideoFocusTrap(true);
            }}
          />
        </PopoverButton>
        <PopoverPanel
          anchor={PANEL_ANCHOR}
          transition
          {...popoverInteractionHandlers}
          className={cx(
            "z-10 flex w-105 origin-top flex-col overflow-visible!",
            "flex origin-top flex-col transition duration-300 ease-out data-closed:translate-y-8 data-closed:opacity-0",
          )}
        >
          {({ open }) => {
            checkIfStateChanged("virtual-media", open);
            return (
              <div className="mx-auto w-full max-w-xl">
                <MountPopopover />
              </div>
            );
          }}
        </PopoverPanel>
      </Popover>
    </div>
  );

  const renderKeyTapperButton = (fullWidth = false, textAlign: "left" | "center" = "center") => (
    <div title={t("Key Tapper")} className={cx("relative", { "w-full": fullWidth })}>
      <Popover>
        <PopoverButton as={Fragment}>
          <Button
            size="BAR"
            {...labelled(fullWidth, t("Key Tapper"))}
            fullWidth={fullWidth}
            textAlign={textAlign}
            LeadingIcon={({ className }) => (
              <DottedIcon dotClass={keyTapperActive ? "bg-blue-700" : undefined}>
                <LuRepeat className={className} />
              </DottedIcon>
            )}
            onClick={() => {
              setDisableVideoFocusTrap(true);
            }}
          />
        </PopoverButton>
        <PopoverPanel
          anchor={PANEL_ANCHOR}
          transition
          {...popoverInteractionHandlers}
          className={cx(
            "z-10 flex w-105 origin-top flex-col overflow-visible!",
            "flex origin-top flex-col transition duration-300 ease-out data-closed:translate-y-8 data-closed:opacity-0",
          )}
        >
          {({ open }) => {
            checkIfStateChanged("key-tapper", open);
            return (
              <div className="mx-auto w-full max-w-xl" {...popoverInteractionHandlers}>
                <KeyTapperPopover />
              </div>
            );
          }}
        </PopoverPanel>
      </Popover>
    </div>
  );

  const renderWakeOnLanButton = (fullWidth = false, textAlign: "left" | "center" = "center") => (
    <div className={cx({ "w-full": fullWidth })}>
      <Popover>
        <PopoverButton as={Fragment}>
          <Button
            size="BAR"
            theme="light"
            fullWidth={fullWidth}
            textAlign={textAlign}
            text={t("Wake on LAN")}
            onClick={() => {
              setDisableVideoFocusTrap(true);
            }}
            LeadingIcon={({ className }) => (
              <svg
                className={className}
                xmlns="http://www.w3.org/2000/svg"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <path d="m15 20 3-3h2a2 2 0 0 0 2-2V6a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h2l3 3z" />
                <path d="M6 8v1" />
                <path d="M10 8v1" />
                <path d="M14 8v1" />
                <path d="M18 8v1" />
              </svg>
            )}
          />
        </PopoverButton>
        <PopoverPanel
          anchor={PANEL_ANCHOR}
          transition
          style={{
            transitionProperty: "opacity",
          }}
          className={cx(
            "z-10 flex w-105 origin-top flex-col overflow-visible!",
            "flex origin-top flex-col transition duration-300 ease-out data-closed:translate-y-8 data-closed:opacity-0",
          )}
        >
          {({ open }) => {
            checkIfStateChanged("wake-on-lan", open);
            return (
              <div className="mx-auto w-full max-w-xl">
                <WakeOnLanModal />
              </div>
            );
          }}
        </PopoverPanel>
      </Popover>
    </div>
  );

  const renderVirtualKeyboardButton = () => (
    <div title={t("Virtual Keyboard")}>
      <Button
        size="BAR"
        theme="toolbar"
        aria-label={t("Virtual Keyboard")}
        aria-pressed={isVirtualKeyboardEnabled}
        LeadingIcon={LuKeyboard}
        onClick={() => setVirtualKeyboardEnabled(!isVirtualKeyboardEnabled)}
      />
    </div>
  );

  /** Click opens or closes the macro line; its pin is on the line itself. */
  const renderMacroButton = () => (
    // The bar's outside-click close leaves this button to its own toggle.
    <div title={t("MacroBar.Title")} data-macro-bar-toggle>
      <Button
        size="BAR"
        theme="toolbar"
        aria-label={t("MacroBar.Title")}
        aria-pressed={macroBarPinned || macroBarOpen}
        LeadingIcon={({ className }) => (
          <DottedIcon dotClass={macroRunning ? "bg-blue-700" : undefined}>
            <LuCommand className={className} />
          </DottedIcon>
        )}
        onClick={e => {
          // Keys would otherwise go to this focused button, not the target.
          e.currentTarget.blur();
          // Closing it by hand also releases the pin.
          if (macroBarPinned) setMacroBarPinned(false);
          setMacroBarOpen(!(macroBarOpen || macroBarPinned));
        }}
      />
    </div>
  );

  /** The less used functions, with their text. */
  const renderMoreButton = () =>
    canControl && (
      <Popover title={t("MoreActions")}>
        {({ open }) => {
          checkIfStateChanged("more-actions", open);
          return (
            <>
              <PopoverButton as={Fragment}>
                <Button
                  size="BAR"
                  theme="toolbar"
                  aria-label={t("MoreActions")}
                  LeadingIcon={EllipsisHorizontalIcon}
                  onClick={() => setDisableVideoFocusTrap(true)}
                />
              </PopoverButton>
              <PopoverPanel
                anchor="bottom start"
                transition
                className={cx(
                  "z-10 mt-1 w-48 origin-top rounded-md border border-slate-800/20 bg-white p-1.5 shadow-lg dark:border-slate-600 dark:bg-slate-900",
                  "transition duration-200 ease-out data-closed:translate-y-2 data-closed:opacity-0",
                )}
              >
                {renderWakeOnLanButton(true, "left")}
              </PopoverPanel>
            </>
          );
        }}
      </Popover>
    );

  const renderSettingsButton = () => (
    <div title={t("Settings")}>
      <Button
        size="BAR"
        theme="toolbar"
        aria-label={t("Settings")}
        LeadingIcon={LuSettings}
        onClick={() => {
          setDisableVideoFocusTrap(true);
          navigateTo("/settings");
        }}
      />
    </div>
  );

  /** Only offer sign-out when this browser holds a device access token. */
  const renderSignOutButton = (fullWidth = false, textAlign: "left" | "center" = "center") =>
    hasToken ? (
      <Button
        size="BAR"
        theme={fullWidth ? "light" : "toolbar"}
        fullWidth={fullWidth}
        textAlign={textAlign}
        text={t("Sign Out")}
        LeadingIcon={LuLogOut}
        onClick={() => signOut()}
      />
    ) : null;

  const renderAudioButton = () =>
    audioPlaybackAllowed && (
      <div title={audioStatus}>
        <Button
          size="BAR"
          theme="toolbar"
          aria-label={t("Audio")}
          aria-pressed={!muted}
          LeadingIcon={muted ? LuVolumeOff : LuVolume2}
          onClick={toggleAudio}
        />
      </div>
    );

  const renderControlButton = () =>
    canControl && (
      <div
        title={t(controlMode ? "ControlMode.On" : "ControlMode.Off")}
        className={cx(controlFlashing && "animate-controlFlash")}
      >
        <Button
          size="BAR"
          theme={controlFlashing ? "danger" : "toolbar"}
          aria-pressed={controlMode}
          text={t("ControlMode.Label")}
          LeadingIcon={controlMode ? LuMousePointerClick : LuMousePointerBan}
          onClick={e => {
            // Keys would otherwise go to this focused button, not the target.
            e.currentTarget.blur();
            setControlMode(!controlMode);
          }}
        />
      </div>
    );

  const renderNativeScaleButton = () =>
    canNativeScale && (
      <Button
        size="BAR"
        theme="toolbar"
        aria-pressed={nativeScale}
        text={t("Native Scale")}
        LeadingIcon={LuRatio}
        onClick={() => setNativeScale(!nativeScale)}
      />
    );

  /** The current video input as an image, or null (already reported). */
  const fetchScreenshot = async (format: ScreenshotFormat) => {
    const outcome = await requestValue(
      { case: "requestScreenshot", value: { format } },
      "requestScreenshot",
    );
    return outcome.ok ? outcome.value.image : null;
  };

  const downloadScreenshot = async (format: ScreenshotFormat) => {
    const image = await fetchScreenshot(format);
    if (image) downloadImage(image, SCREENSHOT_EXT[format], "leafkvm-screenshot");
  };

  const copyScreenshot = async (format: ScreenshotFormat) => {
    let fetchFailed = false;
    // A promise in the item: Safari only allows the write within the click.
    const png = fetchScreenshot(format).then(image => {
      if (!image) {
        fetchFailed = true;
        throw new Error("no screenshot");
      }
      return toPngBlob(image, format);
    });
    try {
      await navigator.clipboard.write([new ClipboardItem({ "image/png": png })]);
      notifications.success(t("ScreenshotCopied"));
    } catch (error) {
      if (!fetchFailed) notifications.error(t("ScreenshotCopyFailed", { error: String(error) }));
    }
  };

  const screenshotActions = [ScreenshotFormat.JPEG, ScreenshotFormat.PNG].flatMap(format => [
    ...(canCopyImage()
      ? [{ format, label: t("ScreenshotCopy"), Icon: LuCopy, run: copyScreenshot }]
      : []),
    { format, label: t("ScreenshotDownload"), Icon: LuDownload, run: downloadScreenshot },
  ]);

  /** Asks for the format; shown only while there is an input signal. */
  const renderScreenshotButton = (fullWidth = false, textAlign: "left" | "center" = "center") =>
    signalPresent && (
      <div title={t("Screenshot")} className={cx("relative", { "w-full": fullWidth })}>
        <Popover>
          {({ open }) => {
            checkIfStateChanged("screenshot", open);
            return (
              <>
                <PopoverButton as={Fragment}>
                  <Button
                    size="BAR"
                    {...labelled(fullWidth, t("Screenshot"))}
                    fullWidth={fullWidth}
                    textAlign={textAlign}
                    LeadingIcon={LuCamera}
                    onClick={() => setDisableVideoFocusTrap(true)}
                  />
                </PopoverButton>
                <PopoverPanel
                  anchor={PANEL_ANCHOR}
                  transition
                  className={cx(
                    "z-10 flex w-28 origin-top flex-col gap-y-1 rounded-md border border-slate-800/20 bg-white p-1.5 shadow-lg dark:border-slate-600 dark:bg-slate-900",
                    "transition duration-200 ease-out data-closed:translate-y-2 data-closed:opacity-0",
                  )}
                >
                  {({ close }) => (
                    <>
                      {screenshotActions.map(({ format, label, Icon, run }) => (
                        <div key={`${format}-${label}`} title={label}>
                          <Button
                            size="SM"
                            theme="blank"
                            fullWidth
                            textAlign="left"
                            text={SCREENSHOT_EXT[format].toUpperCase()}
                            LeadingIcon={Icon}
                            aria-label={`${label} ${SCREENSHOT_EXT[format].toUpperCase()}`}
                            onClick={async () => {
                              await run(format);
                              close();
                            }}
                          />
                        </div>
                      ))}
                    </>
                  )}
                </PopoverPanel>
              </>
            );
          }}
        </Popover>
      </div>
    );

  /** Freezes the picture to read text off part of it; shown while there is
   * an input signal, and while the picture is frozen, to leave it. */
  const renderTextRecognitionButton = (
    fullWidth = false,
    textAlign: "left" | "center" = "center",
    onStart?: () => void,
  ) =>
    (signalPresent || textRecognition) && (
      <div title={t("TextRecognition.Title")} className={cx({ "w-full": fullWidth })}>
        <Button
          size="BAR"
          {...labelled(fullWidth, t("TextRecognition.Title"))}
          fullWidth={fullWidth}
          textAlign={textAlign}
          theme={fullWidth ? (textRecognition ? "primary" : "light") : "toolbar"}
          aria-pressed={textRecognition}
          LeadingIcon={LuScanText}
          onClick={e => {
            // Escape would otherwise go to this focused button, not the picture.
            e.currentTarget.blur();
            if (textRecognition) {
              exitTextRecognition();
            } else {
              onStart?.();
              // Not awaited: the picture freezes at once, and this button
              // stays the way out.
              void startTextRecognition();
            }
          }}
        />
      </div>
    );

  const renderFullscreenButton = () => (
    <div title={t("Fullscreen")}>
      <Button
        size="BAR"
        theme="toolbar"
        aria-label={t("Fullscreen")}
        LeadingIcon={LuMaximize}
        onClick={() => requestFullscreen()}
      />
    </div>
  );

  return (
    <Container className="border-b border-b-slate-800/20 bg-white dark:border-b-slate-300/20 dark:bg-slate-900">
      {audioPlaybackAllowed && <audio hidden ref={audioRef} />}
      <div
        onKeyUp={e => e.stopPropagation()}
        onKeyDown={e => e.stopPropagation()}
        className="py-1.5"
      >
        <div className="md:hidden">
          <div className="relative flex flex-wrap items-center justify-end gap-1.5">
            <div className="flex items-center gap-1">
              {renderAudioButton()}
              {renderControlButton()}
              {canControl && renderMacroButton()}
              {canControl && renderVirtualKeyboardButton()}
              {canAdmin && renderSettingsButton()}
              <Popover>
                {({ open }) => {
                  checkIfStateChanged("mobile-more-actions", open);
                  return (
                    <>
                      <PopoverButton as={Fragment}>
                        <button
                          type="button"
                          aria-label={t("MoreActions")}
                          className="flex h-8 w-9 shrink-0 items-center justify-center rounded-sm border border-transparent outline-hidden transition-all duration-200 hover:border-blue-700/50 hover:bg-blue-50 focus-visible:ring-2 focus-visible:ring-blue-700 focus-visible:ring-offset-2 active:border-blue-700/60 active:bg-blue-200 data-open:border-transparent data-open:bg-slate-200 data-open:hover:bg-slate-200 dark:text-white dark:hover:border-blue-400/50 dark:hover:bg-blue-900/40 dark:active:border-blue-400/60 dark:active:bg-blue-800/80 dark:data-open:border-transparent dark:data-open:bg-slate-600 dark:data-open:hover:bg-slate-600"
                          onClick={() => {
                            setDisableVideoFocusTrap(true);
                          }}
                        >
                          <EllipsisHorizontalIcon className="h-6 w-6 text-black dark:text-white" />
                        </button>
                      </PopoverButton>
                      <PopoverPanel
                        anchor="bottom"
                        transition
                        className={cx(
                          "z-10 mt-3 grid w-[calc(100vw-1rem)] max-w-none origin-top grid-cols-2 gap-2 rounded-md border border-slate-800/20 bg-white px-1.5 py-3 shadow-lg dark:border-slate-600 dark:bg-slate-900",
                          "transition duration-200 ease-out data-closed:translate-y-2 data-closed:opacity-0",
                          "!left-1/2 !-translate-x-1/2",
                        )}
                      >
                        {({ close }) => (
                          <>
                            {canAdmin && renderWebTerminalButton(true)}
                            {canControl && renderPasteButton(true)}
                            {canControl && renderVirtualMediaButton(true)}
                            {canControl && renderWakeOnLanButton(true)}
                            {canControl && renderKeyTapperButton(true)}
                            {renderScreenshotButton(true)}
                            {renderTextRecognitionButton(true, "center", close)}
                            {renderSignOutButton(true)}
                          </>
                        )}
                      </PopoverPanel>
                    </>
                  );
                }}
              </Popover>
            </div>
          </div>
        </div>

        <div className="hidden flex-wrap items-center justify-between gap-x-4 gap-y-2 md:flex">
          <div className="relative flex flex-wrap items-center gap-x-0.5 gap-y-2">
            {canAdmin && renderWebTerminalButton()}
            {canControl && renderPasteButton()}
            {canControl && renderVirtualMediaButton()}
            {canControl && renderKeyTapperButton()}
            {canControl && renderVirtualKeyboardButton()}
            {canControl && renderMacroButton()}
            {renderMoreButton()}
          </div>
          <div className="flex flex-wrap items-center gap-x-2 gap-y-2">
            <div className="flex items-center gap-x-1">
              {canAdmin && renderSettingsButton()}
              {renderSignOutButton()}
            </div>
            <div className={GROUP_DIVIDER} />
            <div className="flex items-center gap-x-1">
              {renderAudioButton()}
              {renderControlButton()}
              {renderNativeScaleButton()}
              {renderScreenshotButton()}
              {renderTextRecognitionButton()}
              {renderFullscreenButton()}
            </div>
          </div>
        </div>
      </div>
    </Container>
  );
}
