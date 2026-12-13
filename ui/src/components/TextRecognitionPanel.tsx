import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuChevronDown, LuChevronUp, LuCopy, LuScanText, LuX } from "react-icons/lu";

import { Button } from "@components/Button";
import Card from "@/components/Card";
import LoadingSpinner from "@/components/LoadingSpinner";
import TextArea from "@/components/TextArea";
import { useSettingsStore, type TextRecognitionMode } from "@/hooks/stores";
import {
  exitTextRecognition,
  setTextRecognitionMode,
  useTextRecognition,
} from "@/hooks/useTextRecognition";
import notifications from "@/notifications";
import { cx } from "@/tv";

/** How long the panel stays out after the pointer has left it. */
const COLLAPSE_DELAY_MS = 600;
/** How long the panel shows itself when something new happens. */
const SHOW_NEWS_MS = 2500;

/** Copies `text` without the clipboard API (none outside a secure context,
 * e.g. plain http): as the selection of a scratch text box in `host`. */
function copyBySelection(text: string, host: HTMLElement): void {
  const scratch = document.createElement("textarea");
  scratch.value = text;
  scratch.readOnly = true;
  scratch.className = "fixed top-0 left-0 opacity-0";
  host.append(scratch);
  scratch.select();
  const copied = document.execCommand("copy");
  scratch.remove();
  if (!copied) throw new Error("copy refused");
}

const MODES = {
  region: { label: "TextRecognition.ModeRegion", hint: "TextRecognition.ModeRegionHint" },
  overlay: { label: "TextRecognition.ModeOverlay", hint: "TextRecognition.ModeOverlayHint" },
} as const;

/** Region | Overlay, as radio buttons drawn as a segmented control. The
 * choice is a setting, and applies to the picture frozen now. */
function ModeSwitch({ mode }: { mode: TextRecognitionMode }) {
  const { t } = useTranslation();
  const name = useId();
  return (
    <div
      role="radiogroup"
      aria-label={t("TextRecognition.ModeGroup")}
      className="flex shrink-0 overflow-hidden rounded-sm border border-slate-800/30 text-xs font-medium dark:border-slate-300/20"
    >
      {(Object.keys(MODES) as TextRecognitionMode[]).map(option => (
        <label
          key={option}
          title={t(MODES[option].hint)}
          className={cx(
            "flex h-7 cursor-pointer items-center px-2 has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-blue-700 has-[:focus-visible]:ring-inset",
            mode === option
              ? "bg-blue-700 text-white"
              : "bg-white text-slate-700 hover:bg-blue-50 dark:bg-slate-800 dark:text-slate-300 dark:hover:bg-slate-700",
          )}
        >
          <input
            type="radio"
            name={name}
            value={option}
            checked={mode === option}
            onChange={() => setTextRecognitionMode(option)}
            className="sr-only"
          />
          {t(MODES[option].label)}
        </label>
      ))}
    </div>
  );
}

/** How white the tint over the picture is in overlay mode (a setting),
 * applied as it is moved. */
function TintSlider() {
  const { t } = useTranslation();
  const tint = useSettingsStore(state => state.textRecognitionTint);
  const setTint = useSettingsStore(state => state.setTextRecognitionTint);
  const label = t("TextRecognition.Tint");
  const percent = `${Math.round(tint * 100)}%`;
  return (
    <label
      title={`${label}: ${percent}`}
      className="flex shrink-0 items-center gap-x-1 text-xs text-slate-700 tabular-nums dark:text-slate-300"
    >
      <input
        type="range"
        min={0}
        max={100}
        step={5}
        value={Math.round(tint * 100)}
        aria-label={label}
        aria-valuetext={percent}
        onChange={e => setTint(Number(e.target.value) / 100)}
        className="w-20 cursor-pointer accent-blue-700"
      />
      <span aria-hidden className="w-8 text-right">
        {percent}
      </span>
    </label>
  );
}

/**
 * The text recognition panel over the picture: what is going on, the mode
 * (and in overlay mode the tint), Exit, and what was read, with Copy. Out of the way like a toolbar: folded to a tab
 * at the picture's edge, out while the pointer is over it, while it has
 * keyboard focus or a text selection, when the tab is clicked (until it is
 * clicked again), and for a moment at the start and when a read ends.
 */
export default function TextRecognitionPanel({ atBottom }: { atBottom: boolean }) {
  const { t } = useTranslation();
  const { phase, mode, picture, busy, result } = useTextRecognition();
  const panelId = useId();
  const panelRef = useRef<HTMLDivElement>(null);
  const leaveTimer = useRef<ReturnType<typeof setTimeout>>(undefined);

  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const [selecting, setSelecting] = useState(false);
  const [pinned, setPinned] = useState(false);

  // News (the start, a read ending) shows the panel for a moment: each is
  // counted, and the count shown until its moment has passed.
  const [news, setNews] = useState(1);
  const [newsSeen, setNewsSeen] = useState(0);
  const [wasBusy, setWasBusy] = useState(busy);
  if (wasBusy !== busy) {
    setWasBusy(busy);
    if (!busy) setNews(news + 1);
  }
  useEffect(() => {
    const timer = setTimeout(() => setNewsSeen(news), SHOW_NEWS_MS);
    return () => clearTimeout(timer);
  }, [news]);

  useEffect(() => {
    const onSelectionChange = () => {
      const selection = document.getSelection();
      const anchor = selection?.isCollapsed ? null : selection?.anchorNode;
      setSelecting(!!anchor && !!panelRef.current?.contains(anchor));
    };
    document.addEventListener("selectionchange", onSelectionChange);
    return () => {
      document.removeEventListener("selectionchange", onSelectionChange);
      clearTimeout(leaveTimer.current);
    };
  }, []);

  const expanded = hovered || focused || selecting || pinned || news !== newsSeen;

  const text = result?.lines.map(line => line.text).join("\n") ?? "";

  const copyText = async () => {
    try {
      if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(text);
      else copyBySelection(text, panelRef.current ?? document.body);
      notifications.success(t("TextRecognition.Copied"));
    } catch (error) {
      notifications.error(t("TextRecognition.CopyFailed", { error: String(error) }));
    }
  };

  const status =
    phase === "capturing" && !picture
      ? t("TextRecognition.Capturing")
      : busy
        ? t("TextRecognition.Recognizing")
        : result && !result.lines.length
          ? t(mode === "overlay" ? "TextRecognition.NoTextInFrame" : "TextRecognition.NoText")
          : t(mode === "overlay" ? "TextRecognition.OverlayHint" : "TextRecognition.Hint");

  const Chevron = expanded === atBottom ? LuChevronDown : LuChevronUp;

  return (
    <div
      ref={panelRef}
      // A press on the panel selects its text, not a region.
      onPointerDown={e => e.stopPropagation()}
      onPointerEnter={() => {
        clearTimeout(leaveTimer.current);
        setHovered(true);
      }}
      onPointerLeave={() => {
        clearTimeout(leaveTimer.current);
        leaveTimer.current = setTimeout(() => setHovered(false), COLLAPSE_DELAY_MS);
      }}
      // Keyboard focus keeps it out; a click on a button does not.
      onFocus={e => setFocused(e.target.matches(":focus-visible"))}
      onBlur={e => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setFocused(false);
      }}
      className={cx(
        "absolute left-1/2 flex w-[min(36rem,calc(100%-1rem))] -translate-x-1/2 cursor-auto items-center select-text",
        atBottom ? "bottom-0 flex-col-reverse" : "top-0 flex-col",
      )}
    >
      <div
        id={panelId}
        className={cx(
          "grid w-full transition-[grid-template-rows,opacity] duration-200 ease-out",
          expanded ? "grid-rows-[1fr] opacity-100" : "grid-rows-[0fr] opacity-0",
        )}
      >
        <div className="min-h-0 overflow-hidden">
          <div className={atBottom ? "pb-2" : "pt-2"}>
            <Card className="space-y-2 p-2 shadow-lg!">
              <div className="flex items-center gap-x-2">
                {busy || !picture ? (
                  <LoadingSpinner className="h-5 w-5 text-blue-700 dark:text-blue-400" />
                ) : (
                  <LuScanText className="h-5 w-5 shrink-0 text-blue-700 dark:text-blue-400" />
                )}
                <p
                  role="status"
                  title={status}
                  className="min-w-0 grow truncate text-sm text-slate-700 dark:text-slate-300"
                >
                  {status}
                </p>
                {mode === "overlay" && <TintSlider />}
                <ModeSwitch mode={mode} />
                <div title={t("TextRecognition.ExitTitle")}>
                  <Button
                    size="XS"
                    theme="light"
                    text={t("TextRecognition.Exit")}
                    aria-label={t("TextRecognition.ExitTitle")}
                    LeadingIcon={LuX}
                    onClick={exitTextRecognition}
                  />
                </div>
              </div>
              {!!result?.lines.length && (
                <>
                  {/* Overlay mode lays the text over the picture instead. */}
                  {mode === "region" && (
                    <TextArea
                      readOnly
                      value={text}
                      rows={Math.min(8, Math.max(2, result.lines.length))}
                      aria-label={t("TextRecognition.Result")}
                      className="resize-y select-text"
                    />
                  )}
                  <div className="flex justify-end">
                    <div title={t("TextRecognition.CopyTitle")}>
                      <Button
                        size="XS"
                        theme="primary"
                        text={t("TextRecognition.Copy")}
                        aria-label={t("TextRecognition.CopyTitle")}
                        LeadingIcon={LuCopy}
                        onClick={copyText}
                      />
                    </div>
                  </div>
                </>
              )}
            </Card>
          </div>
        </div>
      </div>
      <button
        type="button"
        aria-label={t("TextRecognition.ShowPanel")}
        title={t("TextRecognition.ShowPanel")}
        aria-expanded={expanded}
        aria-controls={panelId}
        onClick={() => setPinned(!pinned)}
        className={cx(
          "flex h-5 items-center gap-x-1 border border-slate-800/20 bg-white/90 px-2 text-blue-700 shadow-sm outline-hidden focus-visible:ring-2 focus-visible:ring-blue-700 dark:border-slate-300/20 dark:bg-slate-800/90 dark:text-blue-400",
          atBottom ? "rounded-t-md border-b-0" : "rounded-b-md border-t-0",
        )}
      >
        {busy || !picture ? (
          <LoadingSpinner className="h-3.5 w-3.5" />
        ) : (
          <LuScanText className="h-3.5 w-3.5" />
        )}
        <Chevron className="h-3.5 w-3.5" />
      </button>
    </div>
  );
}
