import { ExclamationCircleIcon } from "@heroicons/react/16/solid";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuCornerDownLeft, LuPause, LuPlay, LuSquare } from "react-icons/lu";

import { canType } from "@/api/index";
import { cx } from "@/tv";
import {
  useHidStore,
  useMacroActivityStore,
  usePasteStore,
  useSettingsStore,
  useUiStore,
} from "@/hooks/stores";
import { useProperty } from "@/hooks/useProperty";
import useKeyboard from "@/hooks/useKeyboard";
import useKeyboardLayout from "@/hooks/useKeyboardLayout";
import useKeyboardLayoutTable from "@/hooks/useKeyboardLayoutTable";
import { reportFailure } from "@/hooks/useKvmClient";
import { Button } from "@components/Button";
import { GridCard } from "@components/Card";
import { InputFieldWithLabel } from "@components/InputField";
import { PopoverHeader } from "@components/popovers/PopoverHeader";
import { TextAreaWithLabel } from "@components/TextArea";

// uint32 max value / 4
const pasteMaxLength = 1073741824;

export default function PasteModal() {
  const { t } = useTranslation();
  const TextAreaRef = useRef<HTMLTextAreaElement>(null);
  const { isPasteInProgress, isPastePaused } = useHidStore();
  const {
    text: pasteText,
    delay: delayValue,
    setText: setPasteText,
    setDelay: setDelayValue,
  } = usePasteStore();
  const { current, pasteProgress, startedAt, pausedAt, pausedMs, pending } =
    useMacroActivityStore();
  const progress = pasteProgress?.executionId === current?.executionId ? pasteProgress : null;
  const percent = progress
    ? Math.min(100, Math.max(0, (progress.current / progress.total) * 100))
    : 0;
  const isStarting = pending?.kind === "paste";
  const { setDisableVideoFocusTrap } = useUiStore();

  const { executePaste, cancelExecuteMacro, pauseExecuteMacro, resumeExecuteMacro } = useKeyboard();

  const [elapsed, setElapsed] = useState(0);
  const delay = useMemo(() => {
    if (delayValue < 50 || delayValue > 65534) {
      return 100;
    }
    return delayValue;
  }, [delayValue]);

  const debugMode = useSettingsStore(state => state.debugMode);
  const delayClassName = useMemo(() => (debugMode ? "" : "hidden"), [debugMode]);

  const { setKeyboardLayout } = useSettingsStore();
  const { selectedKeyboard, layoutId } = useKeyboardLayout();
  // The device's table for the layout: what keyboard::type can type. Until it
  // loads nothing is flagged (and pasting waits); without it (older firmware,
  // request failed) the server refuses a paste it cannot type.
  const layoutTable = useKeyboardLayoutTable(layoutId);
  const invalidChars = useMemo(
    () =>
      layoutTable
        ? [...new Set(Array.from(pasteText).filter(char => !canType(layoutTable, char)))]
        : [],
    [pasteText, layoutTable],
  );

  useEffect(() => {
    const update = () =>
      setElapsed(
        isPasteInProgress
          ? Math.max(0, Math.floor(((pausedAt ?? Date.now()) - startedAt - pausedMs) / 1000))
          : 0,
      );
    const initial = setTimeout(update, 0);
    const timer = isPasteInProgress && pausedAt === null ? setInterval(update, 500) : undefined;
    return () => {
      clearTimeout(initial);
      clearInterval(timer);
    };
  }, [isPasteInProgress, startedAt, pausedAt, pausedMs]);

  // Device-wide guest layout: `Property.keyboard_layout` is config-backed
  // on the server (arrives in the on-connect burst). Empty means unset, and
  // the store keeps whatever the keyboard settings page last chose. The
  // paste script names this layout (keyboard::set_layout), so the server
  // types with the layout shown here.
  const keyboardLayoutProperty = useProperty("keyboardLayout");
  useEffect(() => {
    const layout = keyboardLayoutProperty?.layout;
    if (layout && layout.length > 0) setKeyboardLayout(layout);
  }, [keyboardLayoutProperty, setKeyboardLayout]);

  const onClosePaste = useCallback(() => {
    setDisableVideoFocusTrap(false);
  }, [setDisableVideoFocusTrap]);

  const onConfirmPaste = useCallback(async () => {
    if (isPasteInProgress || isStarting || layoutTable === undefined) return;

    try {
      await executePaste(pasteText, layoutId, layoutTable, delay);
    } catch (error) {
      reportFailure(error);
    }
  }, [isPasteInProgress, isStarting, layoutTable, pasteText, layoutId, executePaste, delay]);

  useEffect(() => {
    if (TextAreaRef.current) {
      TextAreaRef.current.focus();
    }
  }, []);

  return (
    <GridCard>
      <div className="space-y-4 p-4 py-3">
        <div className="grid h-full grid-rows-(--grid-headerBody)">
          <div className="h-full space-y-4">
            <div className="space-y-4">
              <PopoverHeader
                title={t("Paste text")}
                description={t("PasteModal.Description")}
                onClose={onClosePaste}
              />

              <div
                className="animate-fadeIn space-y-2 opacity-0"
                style={{
                  animationDuration: "0.7s",
                  animationDelay: "0.1s",
                }}
              >
                <div>
                  <div
                    className="w-full"
                    onKeyUp={e => e.stopPropagation()}
                    onKeyDown={e => e.stopPropagation()}
                    onKeyDownCapture={e => e.stopPropagation()}
                    onKeyUpCapture={e => e.stopPropagation()}
                  >
                    <TextAreaWithLabel
                      ref={TextAreaRef}
                      value={pasteText}
                      disabled={isPasteInProgress || isStarting}
                      label={t("PasteModal.PasteFromHost")}
                      rows={4}
                      onKeyUp={e => e.stopPropagation()}
                      maxLength={pasteMaxLength}
                      onKeyDown={e => {
                        e.stopPropagation();
                        if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                          e.preventDefault();
                          onConfirmPaste();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          onClosePaste();
                        }
                      }}
                      onChange={e => setPasteText(e.target.value)}
                    />

                    {invalidChars.length > 0 && (
                      <div className="mt-2 flex items-center gap-x-2">
                        <ExclamationCircleIcon className="h-4 w-4 text-red-500 dark:text-red-400" />
                        <span className="text-xs text-red-500 dark:text-red-400">
                          {t("PasteModal.InvalidCharactersWarning", {
                            chars: invalidChars.join(", "),
                          })}
                        </span>
                      </div>
                    )}
                  </div>
                </div>
                <div className={cx("text-xs text-slate-600 dark:text-slate-400", delayClassName)}>
                  <InputFieldWithLabel
                    type="number"
                    label={t("PasteModal.DelayBetweenKeys")}
                    placeholder={t("PasteModal.DelayBetweenKeys")}
                    min={50}
                    max={65534}
                    value={delayValue}
                    disabled={isPasteInProgress || isStarting}
                    onChange={e => {
                      setDelayValue(parseInt(e.target.value, 10));
                    }}
                  />
                  {delayValue < 50 ||
                    (delayValue > 65534 && (
                      <div className="mt-2 flex items-center gap-x-2">
                        <ExclamationCircleIcon className="h-4 w-4 text-red-500 dark:text-red-400" />
                        <span className="text-xs text-red-500 dark:text-red-400">
                          {t("PasteModal.DelayMustBeBetween")}
                        </span>
                      </div>
                    ))}
                </div>
                <div className="space-y-4">
                  <p className="text-xs text-slate-600 dark:text-slate-400">
                    {t("PasteModal.SendingTextUsing", {
                      layout: `${layoutId}-${selectedKeyboard.name}`,
                    })}
                  </p>
                </div>
              </div>
            </div>
          </div>
        </div>
        {isPasteInProgress && (
          <div className="rounded-md bg-blue-50 px-3 py-2 text-xs text-blue-900 dark:bg-blue-900/30 dark:text-blue-100">
            {t(isPastePaused ? "MacroActivity.Paused" : "MacroActivity.Running")}
            <span className="ml-2 opacity-70">— {elapsed}s</span>
            {progress && (
              <div className="mt-2 space-y-1.5">
                <div
                  role="progressbar"
                  aria-label={t("Paste text")}
                  aria-valuemin={0}
                  aria-valuemax={progress.total}
                  aria-valuenow={progress.current}
                  className="h-2.5 w-full overflow-hidden rounded-sm bg-slate-200 dark:bg-slate-700"
                >
                  <div
                    className="h-full bg-blue-700 transition-[width] duration-300 ease-out motion-reduce:transition-none dark:bg-blue-500"
                    style={{ width: `${percent}%` }}
                  />
                </div>
                <div className="flex justify-between tabular-nums">
                  <span>
                    {progress.current.toLocaleString()} / {progress.total.toLocaleString()}
                  </span>
                  <span>{Math.round(percent)}%</span>
                </div>
              </div>
            )}
          </div>
        )}
        <div
          className="flex animate-fadeIn items-center justify-end gap-x-2 opacity-0"
          style={{
            animationDuration: "0.7s",
            animationDelay: "0.2s",
          }}
        >
          {isPasteInProgress ? (
            <>
              <Button
                size="SM"
                theme="primary"
                text={t(isPastePaused ? "PasteModal.Resume" : "PasteModal.Pause")}
                onClick={() => void (isPastePaused ? resumeExecuteMacro() : pauseExecuteMacro())}
                LeadingIcon={isPastePaused ? LuPlay : LuPause}
              />
              <Button
                size="SM"
                theme="danger"
                text={t("PasteModal.Stop")}
                onClick={() => cancelExecuteMacro()}
                LeadingIcon={LuSquare}
              />
            </>
          ) : (
            <Button
              size="SM"
              theme="primary"
              text={t("PasteModal.ConfirmPaste")}
              onClick={onConfirmPaste}
              LeadingIcon={LuCornerDownLeft}
              disabled={isStarting || layoutTable === undefined}
              loading={isStarting}
            />
          )}
        </div>
      </div>
    </GridCard>
  );
}
