import { useClose } from "@headlessui/react";
import {
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from "react";
import { useTranslation } from "react-i18next";
import { LuPause, LuPlay, LuPlus, LuSquare, LuX } from "react-icons/lu";
import { PiRecordFill } from "react-icons/pi";

import { Button } from "@components/Button";
import { GridCard } from "@components/Card";
import { cx } from "@/tv";
import FieldLabel from "@components/FieldLabel";
import InputField, { InputFieldWithLabel } from "@components/InputField";
import { PopoverHeader } from "@components/popovers/PopoverHeader";
import { useKeyTapperStore, useUiStore } from "@/hooks/stores";
import useKeyboardLayout from "@/hooks/useKeyboardLayout";
import { useKeyTapperControls } from "@/hooks/useKeyTapper";
import { keys, modifiers } from "@/keyboardMappings";

const TYPICAL_KEY_CODES = [
  "ControlLeft",
  "ControlRight",
  "ShiftLeft",
  "ShiftRight",
  "AltLeft",
  "AltRight",
  "MetaLeft",
  "MetaRight",
  "Escape",
  "F1",
  "F2",
  "F3",
  "F4",
  "F5",
  "F6",
  "F7",
  "F8",
  "F9",
  "F10",
  "F11",
  "F12",
  "PrintScreen",
  "ScrollLock",
  "Pause",
  "Backquote",
  "Digit1",
  "Digit2",
  "Digit3",
  "Digit4",
  "Digit5",
  "Digit6",
  "Digit7",
  "Digit8",
  "Digit9",
  "Digit0",
  "Minus",
  "Equal",
  "Backspace",
  "Tab",
  "KeyQ",
  "KeyW",
  "KeyE",
  "KeyR",
  "KeyT",
  "KeyY",
  "KeyU",
  "KeyI",
  "KeyO",
  "KeyP",
  "BracketLeft",
  "BracketRight",
  "Backslash",
  "CapsLock",
  "KeyA",
  "KeyS",
  "KeyD",
  "KeyF",
  "KeyG",
  "KeyH",
  "KeyJ",
  "KeyK",
  "KeyL",
  "Semicolon",
  "Quote",
  "Enter",
  "KeyZ",
  "KeyX",
  "KeyC",
  "KeyV",
  "KeyB",
  "KeyN",
  "KeyM",
  "Comma",
  "Period",
  "Slash",
  "IntlBackslash",
  "Space",
  "Insert",
  "Home",
  "PageUp",
  "Delete",
  "End",
  "PageDown",
  "ArrowUp",
  "ArrowLeft",
  "ArrowDown",
  "ArrowRight",
  "NumLock",
  "NumpadDivide",
  "NumpadMultiply",
  "NumpadSubtract",
  "Numpad7",
  "Numpad8",
  "Numpad9",
  "NumpadAdd",
  "Numpad4",
  "Numpad5",
  "Numpad6",
  "Numpad1",
  "Numpad2",
  "Numpad3",
  "Numpad0",
  "NumpadDecimal",
  "NumpadEnter",
  "NumpadEqual",
  "NumpadComma",
];

const MODIFIER_CODES = new Set(Object.keys(modifiers));
const VALID_CODES = new Set(TYPICAL_KEY_CODES);

export default function KeyTapperPopover() {
  const { t } = useTranslation();
  const close = useClose();
  const setDisableVideoFocusTrap = useUiStore(s => s.setDisableVideoFocusTrap);
  const { selectedKeyboard } = useKeyboardLayout();

  const key1 = useKeyTapperStore(s => s.key1);
  const key2 = useKeyTapperStore(s => s.key2);
  const key3 = useKeyTapperStore(s => s.key3);
  const startedAt = useKeyTapperStore(s => s.startedAt);
  const pausedAt = useKeyTapperStore(s => s.pausedAt);
  const pausedMs = useKeyTapperStore(s => s.pausedMs);
  const setKey1 = useKeyTapperStore(s => s.setKey1);
  const setKey2 = useKeyTapperStore(s => s.setKey2);
  const setKey3 = useKeyTapperStore(s => s.setKey3);
  const setIntervalMs = useKeyTapperStore(s => s.setIntervalMs);
  const setAutoStopSec = useKeyTapperStore(s => s.setAutoStopSec);
  const { isActive, isPaused, isPending, canControlRun, canStart, start, stop, pause, resume } =
    useKeyTapperControls();

  const keyOptions = useMemo(
    () =>
      TYPICAL_KEY_CODES.filter(value => value in keys || value in modifiers).map(value => {
        const mapped =
          selectedKeyboard.keyDisplayMap[value] || selectedKeyboard.modifierDisplayMap[value];
        const displayLabel = mapped && mapped.trim() ? mapped : value;
        return {
          value,
          displayLabel,
          label: displayLabel === value ? value : `${displayLabel} (${value})`,
        };
      }),
    [selectedKeyboard],
  );

  const labelByValue = useMemo(
    () => new Map(keyOptions.map(option => [option.value, option.displayLabel] as const)),
    [keyOptions],
  );
  const labelFor = useCallback((value: string) => labelByValue.get(value) ?? value, [labelByValue]);

  const selectedKeys = useMemo(
    () => [key1, key2, key3].filter(k => k && k !== "None"),
    [key1, key2, key3],
  );

  const updateSelectedKeys = useCallback(
    (next: string[]) => {
      const [first = "None", second = "None", third = "None"] = next.slice(0, 3);
      setKey1(first);
      setKey2(second);
      setKey3(third);
    },
    [setKey1, setKey2, setKey3],
  );

  const [pickerOpen, setPickerOpen] = useState(false);
  const [query, setQuery] = useState("");
  const pickerRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const availableOptions = useMemo(() => {
    const normalized = query.trim().toLowerCase();
    const rank = (option: (typeof keyOptions)[number]) =>
      option.value.toLowerCase() === normalized || option.displayLabel.toLowerCase() === normalized
        ? 0
        : option.displayLabel.toLowerCase().startsWith(normalized) ||
            option.value.toLowerCase().startsWith(normalized)
          ? 1
          : 2;
    return keyOptions
      .filter(
        option =>
          !selectedKeys.includes(option.value) &&
          (!normalized ||
            option.label.toLowerCase().includes(normalized) ||
            option.value.toLowerCase().includes(normalized)),
      )
      .sort((a, b) => (normalized ? rank(a) - rank(b) : 0));
  }, [keyOptions, query, selectedKeys]);

  const addKey = useCallback(
    (code: string) => {
      if (selectedKeys.length >= 3 || selectedKeys.includes(code)) return;
      updateSelectedKeys([...selectedKeys, code]);
      setQuery("");
      setPickerOpen(false);
    },
    [selectedKeys, updateSelectedKeys],
  );

  useEffect(() => {
    if (!pickerOpen) return;
    const frame = requestAnimationFrame(() => searchRef.current?.focus());
    const handlePointerDown = (e: MouseEvent) => {
      if (pickerRef.current && !pickerRef.current.contains(e.target as Node)) {
        setPickerOpen(false);
        setQuery("");
      }
    };
    document.addEventListener("mousedown", handlePointerDown);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("mousedown", handlePointerDown);
    };
  }, [pickerOpen]);

  // Local state for the number inputs. Editing only touches React state, not
  // Zustand, so typing a digit does not notify any other subscriber. We flush
  // back to the store when the user clicks Start (and on unmount).
  const [intervalMs, setIntervalMsLocal] = useState(() => useKeyTapperStore.getState().intervalMs);
  const [autoStopSec, setAutoStopSecLocal] = useState(
    () => useKeyTapperStore.getState().autoStopSec,
  );

  const flushToStore = useCallback(() => {
    setIntervalMs(intervalMs);
    setAutoStopSec(autoStopSec);
  }, [intervalMs, autoStopSec, setIntervalMs, setAutoStopSec]);

  // Persist any in-progress edits when the popover unmounts.
  const flushRef = useRef(flushToStore);
  useEffect(() => {
    flushRef.current = flushToStore;
  }, [flushToStore]);
  useEffect(() => {
    return () => flushRef.current();
  }, []);

  const handleStart = useCallback(() => {
    flushToStore();
    return start();
  }, [flushToStore, start]);

  const [elapsed, setElapsed] = useState(0);
  useEffect(() => {
    const update = () =>
      setElapsed(
        isActive && startedAt !== null
          ? Math.max(0, Math.floor(((pausedAt ?? Date.now()) - startedAt - pausedMs) / 1000))
          : 0,
      );
    const initialUpdate = setTimeout(update, 0);
    const id = isActive && pausedAt === null ? setInterval(update, 500) : undefined;
    return () => {
      clearTimeout(initialUpdate);
      clearInterval(id);
    };
  }, [isActive, startedAt, pausedAt, pausedMs]);

  const combo = useMemo(() => {
    const parts = selectedKeys.map(labelFor);
    return parts.length > 0 ? parts.join(" + ") : "—";
  }, [selectedKeys, labelFor]);

  const [isRecording, setIsRecording] = useState(false);
  const [recordingKeys, setRecordingKeys] = useState<string[]>([]);
  const heldKeys = useRef<Set<string>>(new Set());
  const pendingCombo = useRef<string[] | null>(null);

  useEffect(() => {
    if (!isRecording) return;

    heldKeys.current.clear();
    pendingCombo.current = null;

    const recompute = () => {
      const nextCombo: string[] = [];
      for (const code of heldKeys.current) {
        if (VALID_CODES.has(code)) {
          nextCombo.push(code);
        }
      }
      const sliced = nextCombo.slice(0, 3);
      pendingCombo.current = sliced;
      setRecordingKeys(sliced);
    };

    const finishRecording = (comboToCommit: string[] | null) => {
      if (comboToCommit && comboToCommit.length > 0) {
        updateSelectedKeys(comboToCommit);
      }
      heldKeys.current.clear();
      pendingCombo.current = null;
      setRecordingKeys([]);
      setIsRecording(false);
    };

    const syncModifiers = (e: KeyboardEvent) => {
      if (!e.ctrlKey) {
        heldKeys.current.delete("ControlLeft");
        heldKeys.current.delete("ControlRight");
      }
      if (!e.shiftKey) {
        heldKeys.current.delete("ShiftLeft");
        heldKeys.current.delete("ShiftRight");
      }
      if (!e.altKey) {
        heldKeys.current.delete("AltLeft");
        heldKeys.current.delete("AltRight");
        heldKeys.current.delete("AltGr");
      }
      if (!e.metaKey) {
        heldKeys.current.delete("MetaLeft");
        heldKeys.current.delete("MetaRight");
      }
    };

    const stopNativeKeyboardEvent = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      e.stopImmediatePropagation();
    };

    const handleDown = (e: KeyboardEvent) => {
      stopNativeKeyboardEvent(e);
      if (e.repeat) return;
      syncModifiers(e);
      if (!MODIFIER_CODES.has(e.code) && !VALID_CODES.has(e.code)) return;
      heldKeys.current.add(e.code);
      recompute();
      if ((pendingCombo.current?.length ?? 0) >= 3) {
        finishRecording(pendingCombo.current);
      }
    };

    const handleUp = (e: KeyboardEvent) => {
      stopNativeKeyboardEvent(e);
      // macOS swallows keyup for non-modifier keys pressed while Meta is held.
      if (e.code === "MetaLeft" || e.code === "MetaRight") {
        for (const code of heldKeys.current) {
          if (!MODIFIER_CODES.has(code)) heldKeys.current.delete(code);
        }
      }
      heldKeys.current.delete(e.code);
      syncModifiers(e);
      if (heldKeys.current.size === 0 && pendingCombo.current) {
        finishRecording(pendingCombo.current);
      }
    };

    const handleBlur = () => {
      finishRecording(null);
    };

    const handleBeforeUnload = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = "";
    };

    window.addEventListener("keydown", handleDown, { capture: true });
    window.addEventListener("keyup", handleUp, { capture: true });
    window.addEventListener("blur", handleBlur);
    window.addEventListener("beforeunload", handleBeforeUnload);
    return () => {
      window.removeEventListener("keydown", handleDown, { capture: true });
      window.removeEventListener("keyup", handleUp, { capture: true });
      window.removeEventListener("blur", handleBlur);
      window.removeEventListener("beforeunload", handleBeforeUnload);
    };
  }, [isRecording, updateSelectedKeys]);

  const stopPopoverKeyboardEvent = useCallback(
    (e: ReactKeyboardEvent) => {
      e.stopPropagation();
      if (e.key === "Escape" && !isRecording) {
        e.preventDefault();
        if (pickerOpen) {
          setPickerOpen(false);
          setQuery("");
        } else {
          setDisableVideoFocusTrap(false);
          close();
        }
      }
    },
    [close, isRecording, pickerOpen, setDisableVideoFocusTrap],
  );

  const displayedKeys = isRecording ? recordingKeys : selectedKeys;
  const progressPercent =
    autoStopSec > 0 ? Math.min(100, Math.max(0, (elapsed / autoStopSec) * 100)) : 0;

  return (
    <GridCard cardClassName="overflow-visible!">
      <div
        className="space-y-4 p-4 py-3"
        onKeyDown={stopPopoverKeyboardEvent}
        onKeyUp={stopPopoverKeyboardEvent}
        onKeyDownCapture={stopPopoverKeyboardEvent}
        onKeyUpCapture={stopPopoverKeyboardEvent}
      >
        <PopoverHeader
          title={t("Key Tapper")}
          description={t("KeyTapper.Description")}
          onClose={() => setDisableVideoFocusTrap(false)}
        />

        <div className="space-y-1.5">
          <FieldLabel label={t("Keys")} />

          <div className="flex min-h-9 flex-wrap items-center gap-1.5">
            {isRecording && displayedKeys.length === 0 ? (
              <div className="flex h-9 flex-1 items-center rounded-sm border border-dashed border-red-400/70 bg-red-50/50 px-3 text-xs text-red-700 dark:border-red-500/50 dark:bg-red-950/30 dark:text-red-300">
                {t("Press keys…")}
              </div>
            ) : (
              displayedKeys.map((key, index) => (
                <Fragment key={`${key}:${index}`}>
                  {index > 0 && (
                    <span className="text-xs font-semibold text-slate-400 select-none dark:text-slate-500">
                      +
                    </span>
                  )}
                  <button
                    type="button"
                    disabled={isActive || isRecording}
                    aria-label={t("SettingsMacros.Visual.RemoveKey", { key: labelFor(key) })}
                    title={key}
                    className="inline-flex h-9 max-w-full items-center gap-1.5 rounded-sm bg-blue-50 px-2.5 text-[0.8125rem] font-medium text-blue-800 transition-colors hover:bg-blue-100 focus:outline-hidden focus-visible:ring-2 focus-visible:ring-blue-700 disabled:pointer-events-none disabled:opacity-60 dark:bg-blue-900/40 dark:text-blue-200 dark:hover:bg-blue-900/60"
                    onClick={() =>
                      updateSelectedKeys(selectedKeys.filter((_, pos) => pos !== index))
                    }
                  >
                    <span className="truncate">{labelFor(key)}</span>
                    {!isRecording && (
                      <LuX className="h-3 w-3 shrink-0 opacity-75" aria-hidden="true" />
                    )}
                  </button>
                </Fragment>
              ))
            )}

            {!isRecording && selectedKeys.length < 3 && (
              <div ref={pickerRef} className="relative flex items-center gap-1.5">
                {selectedKeys.length > 0 && (
                  <span className="text-xs font-semibold text-slate-400 select-none dark:text-slate-500">
                    +
                  </span>
                )}
                <Button
                  type="button"
                  size="SM"
                  theme="light"
                  disabled={isActive}
                  LeadingIcon={LuPlus}
                  title={t("SettingsMacros.Visual.AddKey")}
                  text={
                    selectedKeys.length === 0 ? (
                      t("SettingsMacros.Visual.AddKey")
                    ) : (
                      <span className="sr-only">{t("SettingsMacros.Visual.AddKey")}</span>
                    )
                  }
                  onClick={() =>
                    setPickerOpen(open => {
                      if (open) setQuery("");
                      return !open;
                    })
                  }
                />

                {pickerOpen && (
                  <div
                    role="dialog"
                    aria-label={t("SettingsMacros.Visual.AddKey")}
                    className="absolute top-full left-0 z-100 mt-1 w-64 max-w-[calc(100vw-2rem)] rounded-md border border-slate-800/20 bg-white p-2 text-slate-700 shadow-lg dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200"
                  >
                    <InputField
                      ref={searchRef}
                      type="search"
                      size="SM"
                      aria-label={t("SettingsMacros.Visual.SearchKeys")}
                      placeholder={t("SettingsMacros.Visual.SearchKeys")}
                      value={query}
                      onChange={e => setQuery(e.target.value)}
                      onKeyDown={e => {
                        if (e.key === "Enter" && availableOptions[0]) {
                          e.preventDefault();
                          addKey(availableOptions[0].value);
                        }
                      }}
                    />
                    <div className="mt-1.5 max-h-56 overflow-y-auto">
                      {availableOptions.map(option => (
                        <button
                          key={option.value}
                          type="button"
                          className="flex w-full items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-sm hover:bg-blue-50 focus-visible:bg-blue-50 focus-visible:outline-none dark:hover:bg-slate-800 dark:focus-visible:bg-slate-800"
                          onClick={() => addKey(option.value)}
                        >
                          <span className="font-medium text-slate-900 dark:text-slate-100">
                            {option.displayLabel}
                          </span>
                          {option.displayLabel !== option.value && (
                            <span className="text-xs text-slate-400 dark:text-slate-500">
                              {option.value}
                            </span>
                          )}
                        </button>
                      ))}
                      {!availableOptions.length && (
                        <p className="px-2 py-3 text-xs text-slate-500 dark:text-slate-400">
                          {t("No matching keys")}
                        </p>
                      )}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>

        <div className="grid grid-cols-2 gap-x-3">
          <InputFieldWithLabel
            id="key-tapper-interval"
            size="SM"
            type="number"
            label={t("Interval (ms)")}
            min={100}
            max={5000}
            step={100}
            value={intervalMs}
            disabled={isActive}
            onChange={e => {
              const v = parseInt(e.target.value, 10);
              if (Number.isFinite(v)) setIntervalMsLocal(v);
            }}
          />
          <InputFieldWithLabel
            id="key-tapper-autostop"
            size="SM"
            type="number"
            label={t("Auto-stop after (s)")}
            min={5}
            max={600}
            value={autoStopSec}
            disabled={isActive}
            onChange={e => {
              const v = parseInt(e.target.value, 10);
              if (Number.isFinite(v)) setAutoStopSecLocal(v);
            }}
          />
        </div>

        {isActive && (
          <div className="space-y-1.5 rounded-md bg-blue-50 px-3 py-2 text-xs text-blue-900 dark:bg-blue-900/30 dark:text-blue-100">
            <div className="flex items-center justify-between gap-2">
              <span className="truncate">
                {t("Tapping {{combo}} every {{ms}} ms", { combo, ms: intervalMs })}
              </span>
              <span className="shrink-0 tabular-nums opacity-75">
                {elapsed}s / {autoStopSec}s
              </span>
            </div>
            <div className="h-1.5 w-full overflow-hidden rounded-sm bg-blue-200/70 dark:bg-slate-700">
              <div
                className="h-full bg-blue-700 transition-[width] duration-300 ease-out motion-reduce:transition-none dark:bg-blue-500"
                style={{ width: `${progressPercent}%` }}
              />
            </div>
          </div>
        )}

        <div className="flex items-center justify-between gap-2">
          <div>
            {!isActive && (
              <Button
                size="SM"
                theme={isRecording ? "danger" : "light"}
                text={isRecording ? t("Press keys…") : t("Record")}
                LeadingIcon={({ className }) => (
                  <PiRecordFill
                    className={cx(
                      className,
                      isRecording ? "animate-pulse" : "text-red-500 dark:text-red-400",
                    )}
                  />
                )}
                onClick={() => {
                  setPickerOpen(false);
                  setRecordingKeys([]);
                  setIsRecording(r => !r);
                }}
              />
            )}
          </div>
          <div className="flex items-center gap-2">
            {isActive && (
              <Button
                size="SM"
                theme="primary"
                text={t(isPaused ? "PasteModal.Resume" : "PasteModal.Pause")}
                LeadingIcon={isPaused ? LuPlay : LuPause}
                disabled={!canControlRun}
                onClick={isPaused ? resume : pause}
              />
            )}
            {isActive ? (
              <Button
                size="SM"
                theme="danger"
                text={t("Stop")}
                LeadingIcon={LuSquare}
                disabled={!canControlRun}
                loading={isPending}
                onClick={stop}
              />
            ) : (
              <Button
                size="SM"
                theme="primary"
                text={t("Start")}
                LeadingIcon={LuPlay}
                disabled={!canStart || isRecording}
                onClick={handleStart}
              />
            )}
          </div>
        </div>
      </div>
    </GridCard>
  );
}
