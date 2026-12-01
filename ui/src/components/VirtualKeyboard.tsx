import { ChevronDownIcon } from "@heroicons/react/16/solid";
import { AnimatePresence, motion } from "framer-motion";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { IconType } from "react-icons";
import Keyboard from "react-simple-keyboard";
import {
  LuArrowRightToLine,
  LuArrowUp,
  LuCornerDownLeft,
  LuDelete,
  LuKeyboard,
  LuReply,
} from "react-icons/lu";
import { useTranslation } from "react-i18next";

import Card from "@components/Card";
// eslint-disable-next-line import/order
import { Button, LinkButton } from "@components/Button";

import "react-simple-keyboard/build/css/index.css";

import { cx } from "@/tv";
import { useHidStore, useSettingsStore, useUiStore } from "@/hooks/stores";
import useKeyboard from "@/hooks/useKeyboard";
import useKeyboardLayout from "@/hooks/useKeyboardLayout";
import { decodeModifiers, keys, latchingKeys, modifiers } from "@/keyboardMappings";
import { detectKeyboardPlatform, reorderVirtualModifierRows } from "@/lib/keyboardRemap";

const MOBILE_EMPTY = "MobileEmpty";
const MOBILE_EMPTY_WIDE = "MobileEmptyWide";
const MOBILE_HIDE = "MobileHide";
const MOBILE_SWITCH_TO_SYMBOLS = "MobileSwitchToSymbols";
const MOBILE_SWITCH_TO_CONTROLS = "MobileSwitchToControls";
const MOBILE_SWITCH_TO_INPUT = "MobileSwitchToInput";
const MOBILE_SYMBOL_COLON = "MobileSymbolColon";
const MOBILE_SYMBOL_LEFT_PAREN = "MobileSymbolLeftParen";
const MOBILE_SYMBOL_RIGHT_PAREN = "MobileSymbolRightParen";
const MOBILE_SYMBOL_DOLLAR = "MobileSymbolDollar";
const MOBILE_SYMBOL_AMPERSAND = "MobileSymbolAmpersand";
const MOBILE_SYMBOL_AT = "MobileSymbolAt";
const MOBILE_SYMBOL_DOUBLE_QUOTE = "MobileSymbolDoubleQuote";
const MOBILE_SYMBOL_QUESTION = "MobileSymbolQuestion";
const MOBILE_SYMBOL_EXCLAMATION = "MobileSymbolExclamation";

const renderMobileKeyIcon = (Icon: IconType, className?: string) => {
  return renderToStaticMarkup(
    <Icon aria-hidden="true" focusable="false" className={cx("mobile-keycap-icon", className)} />,
  );
};

const MOBILE_BACKSPACE_ICON = renderMobileKeyIcon(LuDelete, "mobile-keycap-icon-backspace");
const MOBILE_TAB_ICON = renderMobileKeyIcon(LuArrowRightToLine, "mobile-keycap-icon-tab");
const MOBILE_ENTER_ICON = renderMobileKeyIcon(LuCornerDownLeft, "mobile-keycap-icon-enter");
const MOBILE_SHIFT_ICON = renderMobileKeyIcon(LuArrowUp, "mobile-keycap-icon-shift");
const MOBILE_BACK_TO_INPUT_LABEL = renderToStaticMarkup(
  <span className="mobile-keycap-label mobile-keycap-label-back">
    <span>Back</span>
    <LuReply
      aria-hidden="true"
      focusable="false"
      className={cx("mobile-keycap-icon", "mobile-keycap-icon-back")}
    />
  </span>,
);
const MOBILE_HIDE_ICON = renderToStaticMarkup(
  <ChevronDownIcon
    aria-hidden="true"
    focusable="false"
    className={cx("mobile-keycap-icon", "mobile-keycap-icon-hide")}
  />,
);

const MobileHideButton = ({ label, onClick }: { label: string; onClick: () => void }) => {
  return (
    <button
      type="button"
      aria-label={label}
      className="mobile-keyboard-hide-button"
      onClick={onClick}
    >
      <ChevronDownIcon className="mobile-keyboard-hide-button-icon" />
    </button>
  );
};

function KeyboardWrapper() {
  const { t } = useTranslation();
  const keyboardRef = useRef<HTMLDivElement>(null);
  const { isAttachedVirtualKeyboardVisible, setAttachedVirtualKeyboardVisibility } = useUiStore();
  const { keyboardLedState, keysDownState, isVirtualKeyboardEnabled, setVirtualKeyboardEnabled } =
    useHidStore();
  const { handleKeyPress, executeMacro } = useKeyboard();
  const { selectedKeyboard } = useKeyboardLayout();
  const platform = detectKeyboardPlatform(navigator.platform, navigator.userAgent);
  const keyRemap = useSettingsStore(state => state.keyRemap);

  const [isDragging, setIsDragging] = useState(false);
  const [position, setPosition] = useState({ x: 0, y: 0 });
  const [newPosition, setNewPosition] = useState({ x: 0, y: 0 });
  const [mobilePage, setMobilePage] = useState<"input" | "controls" | "symbols">("input");
  const [isMobileViewport, setIsMobileViewport] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth < 768 : false,
  );

  const keyDisplayMap = useMemo(() => {
    return selectedKeyboard.keyDisplayMap;
  }, [selectedKeyboard]);

  const mobileKeyDisplayMap = useMemo(() => {
    return {
      ...selectedKeyboard.keyDisplayMap,
      ControlLeft: "Ctrl",
      ControlRight: "Ctrl",
      AltLeft: "Alt",
      AltGr: "Alt",
      MetaLeft: "Meta",
      MetaRight: "Meta",
      Backspace: MOBILE_BACKSPACE_ICON,
      "(Backspace)": MOBILE_BACKSPACE_ICON,
      Tab: MOBILE_TAB_ICON,
      Enter: MOBILE_ENTER_ICON,
      ShiftLeft: MOBILE_SHIFT_ICON,
      ShiftRight: MOBILE_SHIFT_ICON,
      [MOBILE_EMPTY]: "\u00A0",
      [MOBILE_EMPTY_WIDE]: "\u00A0",
      [MOBILE_HIDE]: MOBILE_HIDE_ICON,
      [MOBILE_SWITCH_TO_SYMBOLS]: "123",
      [MOBILE_SWITCH_TO_CONTROLS]: "Func",
      [MOBILE_SWITCH_TO_INPUT]: MOBILE_BACK_TO_INPUT_LABEL,
      CtrlAltDelete: "Ctrl+Alt+Del",
      AltMetaEscape: "Alt+Meta+Esc",
      CtrlAltBackspace: "Ctrl+Alt+Bksp",
      CapsLock: "Caps",
      PrintScreen: "PrtSc",
      ScrollLock: "ScrLk",
      Delete: "Delete",
      [MOBILE_SYMBOL_COLON]: ":",
      [MOBILE_SYMBOL_LEFT_PAREN]: "(",
      [MOBILE_SYMBOL_RIGHT_PAREN]: ")",
      [MOBILE_SYMBOL_DOLLAR]: "$",
      [MOBILE_SYMBOL_AMPERSAND]: "&",
      [MOBILE_SYMBOL_AT]: "@",
      [MOBILE_SYMBOL_DOUBLE_QUOTE]: '"',
      [MOBILE_SYMBOL_QUESTION]: "?",
      [MOBILE_SYMBOL_EXCLAMATION]: "!",
    };
  }, [selectedKeyboard]);

  const virtualKeyboard = useMemo(() => {
    const layout = selectedKeyboard.virtualKeyboard;
    return {
      ...layout,
      main: {
        default: reorderVirtualModifierRows(layout.main.default, platform, keyRemap),
        shift: reorderVirtualModifierRows(layout.main.shift, platform, keyRemap),
      },
    };
  }, [selectedKeyboard, platform, keyRemap]);

  const controlLayout = useMemo(() => {
    return virtualKeyboard.control ?? { default: [], shift: [] };
  }, [virtualKeyboard]);

  const arrowsLayout = useMemo(() => {
    return virtualKeyboard.arrows ?? { default: [] };
  }, [virtualKeyboard]);

  const mobileToolsLayout = useMemo(() => {
    return {
      default: reorderVirtualModifierRows(
        ["ArrowLeft ArrowUp ArrowDown ArrowRight ControlLeft AltLeft MetaLeft"],
        platform,
        keyRemap,
      ),
    };
  }, [platform, keyRemap]);

  const mobileMainLayout = useMemo(() => {
    return {
      default: [
        "KeyQ KeyW KeyE KeyR KeyT KeyY KeyU KeyI KeyO KeyP",
        "KeyA KeyS KeyD KeyF KeyG KeyH KeyJ KeyK KeyL",
        "ShiftLeft KeyZ KeyX KeyC KeyV KeyB KeyN KeyM Backspace",
        `${MOBILE_SWITCH_TO_SYMBOLS} Space Period ${MOBILE_SWITCH_TO_CONTROLS} Enter`,
      ],
      shift: [
        "(KeyQ) (KeyW) (KeyE) (KeyR) (KeyT) (KeyY) (KeyU) (KeyI) (KeyO) (KeyP)",
        "(KeyA) (KeyS) (KeyD) (KeyF) (KeyG) (KeyH) (KeyJ) (KeyK) (KeyL)",
        "ShiftLeft (KeyZ) (KeyX) (KeyC) (KeyV) (KeyB) (KeyN) (KeyM) Backspace",
        `${MOBILE_SWITCH_TO_SYMBOLS} Space Period ${MOBILE_SWITCH_TO_CONTROLS} Enter`,
      ],
    };
  }, []);

  const mobileSymbolsLayout = useMemo(() => {
    return {
      default: [
        "Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9 Digit0",
        `Minus Slash ${MOBILE_SYMBOL_COLON} Semicolon ${MOBILE_SYMBOL_LEFT_PAREN} ${MOBILE_SYMBOL_RIGHT_PAREN} ${MOBILE_SYMBOL_DOLLAR} ${MOBILE_SYMBOL_AMPERSAND} ${MOBILE_SYMBOL_AT}`,
        `${MOBILE_EMPTY_WIDE} Comma ${MOBILE_SYMBOL_QUESTION} ${MOBILE_SYMBOL_EXCLAMATION} Quote ${MOBILE_SYMBOL_DOUBLE_QUOTE} ${MOBILE_EMPTY} ${MOBILE_EMPTY} Backspace`,
        `${MOBILE_SWITCH_TO_INPUT} Space Period ${MOBILE_SWITCH_TO_CONTROLS} Enter`,
      ],
      shift: [
        "Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9 Digit0",
        `Minus Slash ${MOBILE_SYMBOL_COLON} Semicolon ${MOBILE_SYMBOL_LEFT_PAREN} ${MOBILE_SYMBOL_RIGHT_PAREN} ${MOBILE_SYMBOL_DOLLAR} ${MOBILE_SYMBOL_AMPERSAND} ${MOBILE_SYMBOL_AT}`,
        `${MOBILE_EMPTY_WIDE} Comma ${MOBILE_SYMBOL_QUESTION} ${MOBILE_SYMBOL_EXCLAMATION} Quote ${MOBILE_SYMBOL_DOUBLE_QUOTE} ${MOBILE_EMPTY} ${MOBILE_EMPTY} Backspace`,
        `${MOBILE_SWITCH_TO_INPUT} Space Period ${MOBILE_SWITCH_TO_CONTROLS} Enter`,
      ],
    };
  }, []);

  const mobileControlsLayout = useMemo(() => {
    return {
      default: [
        "Escape F1 F2 F3 F4 F5 F6 F7",
        "F8 F9 F10 F11 F12 CapsLock PrintScreen ScrollLock",
        "Pause Insert PageUp Home",
        `Delete End PageDown ${MOBILE_SWITCH_TO_INPUT}`,
      ],
      shift: [
        "Escape F1 F2 F3 F4 F5 F6 F7",
        "F8 F9 F10 F11 F12 CapsLock PrintScreen ScrollLock",
        "Pause Insert PageUp Home",
        `Delete End PageDown ${MOBILE_SWITCH_TO_INPUT}`,
      ],
    };
  }, []);

  const mobileControlsHeaderLayout = useMemo(() => {
    return {
      default: ["CtrlAltDelete AltMetaEscape CtrlAltBackspace"],
      shift: ["CtrlAltDelete AltMetaEscape CtrlAltBackspace"],
    };
  }, []);

  const { isShiftActive } = useMemo(() => {
    return decodeModifiers(keysDownState.modifier);
  }, [keysDownState]);

  const isCapsLockActive = useMemo(() => {
    return keyboardLedState.caps_lock;
  }, [keyboardLedState]);

  const mainLayoutName = useMemo(() => {
    // if you have the CapsLock "latched", then the shift state is inverted
    const effectiveShift = isCapsLockActive ? false === isShiftActive : isShiftActive;
    return effectiveShift ? "shift" : "default";
  }, [isCapsLockActive, isShiftActive]);

  const keyNamesForDownKeys = useMemo(() => {
    const activeModifierMask = keysDownState.modifier || 0;
    const modifierNames = Object.entries(modifiers)
      .filter(([_, mask]) => (activeModifierMask & mask) !== 0)
      .map(([name, _]) => name);

    const keysDown = keysDownState.keys || [];
    const keyNames = Object.entries(keys)
      .filter(([_, value]) => keysDown.includes(value))
      .map(([name, _]) => name);

    return [...modifierNames, ...keyNames, " "]; // we have to have at least one space to avoid keyboard whining
  }, [keysDownState]);

  const isKeyboardAttached = isMobileViewport || isAttachedVirtualKeyboardVisible;

  const startDrag = useCallback(
    (e: MouseEvent | TouchEvent) => {
      if (isMobileViewport) return;
      if (!keyboardRef.current) return;
      if (e instanceof TouchEvent && e.touches.length > 1) return;
      setIsDragging(true);

      const clientX = e instanceof TouchEvent ? e.touches[0].clientX : e.clientX;
      const clientY = e instanceof TouchEvent ? e.touches[0].clientY : e.clientY;

      const rect = keyboardRef.current.getBoundingClientRect();
      setPosition({
        x: clientX - rect.left,
        y: clientY - rect.top,
      });
    },
    [isMobileViewport],
  );

  const onDrag = useCallback(
    (e: MouseEvent | TouchEvent) => {
      if (!keyboardRef.current) return;
      if (isDragging) {
        const clientX = e instanceof TouchEvent ? e.touches[0].clientX : e.clientX;
        const clientY = e instanceof TouchEvent ? e.touches[0].clientY : e.clientY;

        const newX = clientX - position.x;
        const newY = clientY - position.y;

        const rect = keyboardRef.current.getBoundingClientRect();
        const maxX = window.innerWidth - rect.width;
        const maxY = window.innerHeight - rect.height;

        setNewPosition({
          x: Math.min(maxX, Math.max(0, newX)),
          y: Math.min(maxY, Math.max(0, newY)),
        });
      }
    },
    [isDragging, position.x, position.y],
  );

  const endDrag = useCallback(() => {
    setIsDragging(false);
  }, []);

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

  useEffect(() => {
    if (isMobileViewport && !isAttachedVirtualKeyboardVisible) {
      setAttachedVirtualKeyboardVisibility(true);
    }
  }, [isAttachedVirtualKeyboardVisible, isMobileViewport, setAttachedVirtualKeyboardVisibility]);

  useEffect(() => {
    // Is the keyboard detached or attached?
    if (isKeyboardAttached) return;

    const handle = keyboardRef.current;
    if (handle) {
      handle.addEventListener("touchstart", startDrag);
      handle.addEventListener("mousedown", startDrag);
    }

    document.addEventListener("mouseup", endDrag);
    document.addEventListener("touchend", endDrag);

    document.addEventListener("mousemove", onDrag);
    document.addEventListener("touchmove", onDrag);

    return () => {
      if (handle) {
        handle.removeEventListener("touchstart", startDrag);
        handle.removeEventListener("mousedown", startDrag);
      }

      document.removeEventListener("mouseup", endDrag);
      document.removeEventListener("touchend", endDrag);

      document.removeEventListener("mousemove", onDrag);
      document.removeEventListener("touchmove", onDrag);
    };
  }, [isKeyboardAttached, endDrag, onDrag, startDrag]);

  // Hidden, it comes back on its first page.
  const [wasEnabled, setWasEnabled] = useState(isVirtualKeyboardEnabled);
  if (wasEnabled !== isVirtualKeyboardEnabled) {
    setWasEnabled(isVirtualKeyboardEnabled);
    if (!isVirtualKeyboardEnabled) setMobilePage("input");
  }

  const onKeyUp = useCallback(async (_: string, e: MouseEvent | undefined) => {
    e?.preventDefault();
    e?.stopPropagation();
  }, []);

  const onKeyDown = useCallback(
    async (key: string, e: MouseEvent | undefined) => {
      e?.preventDefault();
      e?.stopPropagation();

      // handle the fake key-macros we have defined for common combinations
      if (key === "CtrlAltDelete") {
        await executeMacro([
          { keys: ["Delete"], modifiers: ["ControlLeft", "AltLeft"], delay: 100 },
        ]);
        return;
      }

      if (key === "AltMetaEscape") {
        await executeMacro([{ keys: ["Escape"], modifiers: ["AltLeft", "MetaLeft"], delay: 100 }]);
        return;
      }

      if (key === "CtrlAltBackspace") {
        await executeMacro([
          { keys: ["Backspace"], modifiers: ["ControlLeft", "AltLeft"], delay: 100 },
        ]);
        return;
      }

      if (key === MOBILE_SWITCH_TO_SYMBOLS) {
        setMobilePage("symbols");
        return;
      }

      if (key === MOBILE_EMPTY || key === MOBILE_EMPTY_WIDE) {
        return;
      }

      if (key === MOBILE_SWITCH_TO_CONTROLS) {
        setMobilePage("controls");
        return;
      }

      if (key === MOBILE_HIDE) {
        setVirtualKeyboardEnabled(false);
        return;
      }

      if (key === MOBILE_SWITCH_TO_INPUT) {
        setMobilePage("input");
        return;
      }

      if (key === MOBILE_SYMBOL_COLON) {
        await executeMacro([{ keys: ["Semicolon"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      if (key === MOBILE_SYMBOL_LEFT_PAREN) {
        await executeMacro([{ keys: ["Digit9"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      if (key === MOBILE_SYMBOL_RIGHT_PAREN) {
        await executeMacro([{ keys: ["Digit0"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      if (key === MOBILE_SYMBOL_DOLLAR) {
        await executeMacro([{ keys: ["Digit4"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      if (key === MOBILE_SYMBOL_AMPERSAND) {
        await executeMacro([{ keys: ["Digit7"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      if (key === MOBILE_SYMBOL_AT) {
        await executeMacro([{ keys: ["Digit2"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      if (key === MOBILE_SYMBOL_DOUBLE_QUOTE) {
        await executeMacro([{ keys: ["Quote"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      if (key === MOBILE_SYMBOL_QUESTION) {
        await executeMacro([{ keys: ["Slash"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      if (key === MOBILE_SYMBOL_EXCLAMATION) {
        await executeMacro([{ keys: ["Digit1"], modifiers: ["ShiftLeft"], delay: 50 }]);
        return;
      }

      // if they press any of the latching keys, we send a keypress down event and the release it automatically (on timer)
      if (latchingKeys.includes(key)) {
        console.debug(`Latching key pressed: ${key} sending down and delayed up pair`);
        handleKeyPress(keys[key], true);
        setTimeout(() => handleKeyPress(keys[key], false), 100);
        return;
      }

      // if they press any of the dynamic keys, we send a keypress down event but we don't release it until they click it again
      if (Object.keys(modifiers).includes(key)) {
        const currentlyDown = keyNamesForDownKeys.includes(key);
        console.debug(
          `Dynamic key pressed: ${key} was currently down: ${currentlyDown}, toggling state`,
        );
        handleKeyPress(keys[key], !currentlyDown);
        return;
      }

      // otherwise, just treat it as a down+up pair
      const cleanKey = key.replace(/[()]/g, "");
      console.debug(`Regular key pressed: ${cleanKey} sending down and up pair`);
      handleKeyPress(keys[cleanKey], true);
      setTimeout(() => handleKeyPress(keys[cleanKey], false), 50);
    },
    [executeMacro, handleKeyPress, keyNamesForDownKeys, setVirtualKeyboardEnabled],
  );

  return (
    <div
      className="transition-all duration-500 ease-in-out"
      style={{
        marginBottom: isVirtualKeyboardEnabled ? "0px" : `-${350}px`,
      }}
    >
      <AnimatePresence>
        {isVirtualKeyboardEnabled && (
          <motion.div
            initial={{ opacity: 0, y: "100%" }}
            animate={{ opacity: 1, y: "0%" }}
            exit={{ opacity: 0, y: "100%" }}
            transition={{
              duration: 0.5,
              ease: "easeInOut",
            }}
          >
            <div
              className={cx(
                !isKeyboardAttached ? "fixed top-0 left-0 z-10 select-none" : "relative",
              )}
              ref={keyboardRef}
              style={{
                ...(!isKeyboardAttached
                  ? { transform: `translate(${newPosition.x}px, ${newPosition.y}px)` }
                  : {}),
              }}
            >
              <Card
                className={cx("overflow-hidden", {
                  "rounded-none": isKeyboardAttached,
                  "keyboard-detached": !isKeyboardAttached,
                })}
              >
                <div className="hidden items-center justify-center border-b border-b-slate-800/30 bg-white px-2 py-4 md:flex dark:border-b-slate-300/20 dark:bg-slate-800">
                  <div className="absolute left-2 flex items-center gap-x-2">
                    {isKeyboardAttached ? (
                      <Button
                        size="XS"
                        theme="light"
                        text={t("VirtualKeyboardPanel.Detach")}
                        onClick={() => setAttachedVirtualKeyboardVisibility(false)}
                      />
                    ) : (
                      <Button
                        size="XS"
                        theme="light"
                        text={t("VirtualKeyboardPanel.Attach")}
                        onClick={() => setAttachedVirtualKeyboardVisibility(true)}
                      />
                    )}
                  </div>
                  <h2 className="self-center font-sans text-sm leading-none font-medium text-slate-700 select-none dark:text-slate-300">
                    {t("VirtualKeyboardPanel.Title")}
                  </h2>
                  <div className="absolute right-2 flex items-center gap-x-2">
                    <div className="hidden md:flex gap-x-2 items-center">
                      <LinkButton
                        size="XS"
                        to="settings/keyboard"
                        theme="light"
                        text={selectedKeyboard.name}
                        LeadingIcon={LuKeyboard}
                      />
                      <div className="h-5 w-px bg-slate-800/20 dark:bg-slate-200/20" />
                    </div>

                    <Button
                      size="XS"
                      theme="light"
                      text={t("Common.Hide")}
                      LeadingIcon={ChevronDownIcon}
                      onClick={() => setVirtualKeyboardEnabled(false)}
                    />
                  </div>
                </div>

                <div>
                  <div className="hidden bg-blue-50/80 md:flex md:flex-row dark:bg-slate-700">
                    <Keyboard
                      baseClass="simple-keyboard-main"
                      layoutName={mainLayoutName}
                      onKeyPress={onKeyDown}
                      onKeyReleased={onKeyUp}
                      buttonTheme={[
                        {
                          class: "combination-key",
                          buttons: "CtrlAltDelete AltMetaEscape CtrlAltBackspace",
                        },
                        {
                          class: "down-key",
                          buttons: keyNamesForDownKeys.join(" "),
                        },
                      ]}
                      display={keyDisplayMap}
                      layout={virtualKeyboard.main}
                      disableButtonHold={true}
                      enableLayoutCandidates={false}
                      preventMouseDownDefault={true}
                      preventMouseUpDefault={true}
                      stopMouseDownPropagation={true}
                      stopMouseUpPropagation={true}
                    />

                    <div className="controlArrows">
                      <Keyboard
                        baseClass="simple-keyboard-control"
                        theme="simple-keyboard hg-theme-default hg-layout-default"
                        layoutName="default"
                        onKeyPress={onKeyDown}
                        onKeyReleased={onKeyUp}
                        display={keyDisplayMap}
                        layout={controlLayout}
                        disableButtonHold={true}
                        enableLayoutCandidates={false}
                        preventMouseDownDefault={true}
                        preventMouseUpDefault={true}
                        stopMouseDownPropagation={true}
                        stopMouseUpPropagation={true}
                      />
                      <Keyboard
                        baseClass="simple-keyboard-arrows"
                        theme="simple-keyboard hg-theme-default hg-layout-default"
                        onKeyPress={onKeyDown}
                        onKeyReleased={onKeyUp}
                        display={keyDisplayMap}
                        layout={arrowsLayout}
                        disableButtonHold={true}
                        enableLayoutCandidates={false}
                        preventMouseDownDefault={true}
                        preventMouseUpDefault={true}
                        stopMouseDownPropagation={true}
                        stopMouseUpPropagation={true}
                      />
                    </div>
                    {/* TODO add optional number pad */}
                  </div>

                  <div className="mobile-virtual-keyboard flex flex-col gap-1.5 bg-blue-50/80 p-1 md:hidden dark:bg-slate-700">
                    {mobilePage === "input" ? (
                      <div className="flex flex-col gap-1">
                        <div className="mobile-keyboard-page-header">
                          <Keyboard
                            baseClass="simple-keyboard-arrows simple-keyboard-arrows-mobile simple-keyboard-tools-mobile"
                            theme="simple-keyboard hg-theme-default hg-layout-default"
                            onKeyPress={onKeyDown}
                            onKeyReleased={onKeyUp}
                            buttonTheme={[
                              {
                                class: "down-key",
                                buttons: keyNamesForDownKeys.join(" "),
                              },
                            ]}
                            display={mobileKeyDisplayMap}
                            layout={mobileToolsLayout}
                            disableButtonHold={true}
                            enableLayoutCandidates={false}
                            preventMouseDownDefault={true}
                            preventMouseUpDefault={true}
                            stopMouseDownPropagation={true}
                            stopMouseUpPropagation={true}
                          />
                          <MobileHideButton
                            label={t("Common.Hide")}
                            onClick={() => setVirtualKeyboardEnabled(false)}
                          />
                        </div>
                        <Keyboard
                          baseClass="simple-keyboard-main simple-keyboard-mobile-input"
                          layoutName={mainLayoutName}
                          onKeyPress={onKeyDown}
                          onKeyReleased={onKeyUp}
                          buttonTheme={[
                            {
                              class: "down-key",
                              buttons: keyNamesForDownKeys.join(" "),
                            },
                            {
                              class: "emptySpace",
                              buttons: `${MOBILE_EMPTY} ${MOBILE_EMPTY_WIDE}`,
                            },
                          ]}
                          display={mobileKeyDisplayMap}
                          layout={mobileMainLayout}
                          disableButtonHold={true}
                          enableLayoutCandidates={false}
                          preventMouseDownDefault={true}
                          preventMouseUpDefault={true}
                          stopMouseDownPropagation={true}
                          stopMouseUpPropagation={true}
                        />
                      </div>
                    ) : mobilePage === "symbols" ? (
                      <div className="flex flex-col gap-1">
                        <div className="mobile-keyboard-page-header">
                          <MobileHideButton
                            label={t("Common.Hide")}
                            onClick={() => setVirtualKeyboardEnabled(false)}
                          />
                        </div>
                        <Keyboard
                          baseClass="simple-keyboard-main simple-keyboard-mobile-symbols"
                          layoutName="default"
                          onKeyPress={onKeyDown}
                          onKeyReleased={onKeyUp}
                          buttonTheme={[
                            {
                              class: "down-key",
                              buttons: keyNamesForDownKeys.join(" "),
                            },
                            {
                              class: "emptySpace",
                              buttons: `${MOBILE_EMPTY} ${MOBILE_EMPTY_WIDE}`,
                            },
                          ]}
                          display={mobileKeyDisplayMap}
                          layout={mobileSymbolsLayout}
                          disableButtonHold={true}
                          enableLayoutCandidates={false}
                          preventMouseDownDefault={true}
                          preventMouseUpDefault={true}
                          stopMouseDownPropagation={true}
                          stopMouseUpPropagation={true}
                        />
                      </div>
                    ) : (
                      <div className="flex flex-col gap-1">
                        <div className="mobile-keyboard-page-header">
                          <Keyboard
                            baseClass="simple-keyboard-main simple-keyboard-mobile-controls-header"
                            layoutName={mainLayoutName}
                            onKeyPress={onKeyDown}
                            onKeyReleased={onKeyUp}
                            display={mobileKeyDisplayMap}
                            layout={mobileControlsHeaderLayout}
                            disableButtonHold={true}
                            enableLayoutCandidates={false}
                            preventMouseDownDefault={true}
                            preventMouseUpDefault={true}
                            stopMouseDownPropagation={true}
                            stopMouseUpPropagation={true}
                          />
                          <MobileHideButton
                            label={t("Common.Hide")}
                            onClick={() => setVirtualKeyboardEnabled(false)}
                          />
                        </div>
                        <Keyboard
                          baseClass="simple-keyboard-main simple-keyboard-mobile-controls"
                          layoutName={mainLayoutName}
                          onKeyPress={onKeyDown}
                          onKeyReleased={onKeyUp}
                          buttonTheme={[
                            {
                              class: "down-key",
                              buttons: keyNamesForDownKeys.join(" "),
                            },
                            {
                              class: "emptySpace",
                              buttons: `${MOBILE_EMPTY} ${MOBILE_EMPTY_WIDE}`,
                            },
                          ]}
                          display={mobileKeyDisplayMap}
                          layout={mobileControlsLayout}
                          disableButtonHold={true}
                          enableLayoutCandidates={false}
                          preventMouseDownDefault={true}
                          preventMouseUpDefault={true}
                          stopMouseDownPropagation={true}
                          stopMouseUpPropagation={true}
                        />
                      </div>
                    )}
                  </div>
                </div>
              </Card>
            </div>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}

export default KeyboardWrapper;
