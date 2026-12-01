import { useEffect, useRef } from "react";
import { LuCommand, LuPause, LuPin, LuPlay, LuPlus, LuSquare } from "react-icons/lu";
import { useTranslation } from "react-i18next";

import { Button } from "@components/Button";
import { ListActionButton } from "@components/ListActionButton";
import useKeyboard from "@/hooks/useKeyboard";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { useKvmAccess } from "@/hooks/useKvmClient";
import { useMacros } from "@/hooks/useMacros";
import { useMacroActivityStore, useSettingsStore, useUiStore } from "@/hooks/stores";
import { MacroPhase } from "@/api/gen/input_pb";
import { cx } from "@/tv";

/** The run request can be answered before the macro's first event arrives,
 * so an idle store right after it does not yet mean the macro has finished. */
const FINISHED_SETTLE_MS = 500;

export default function MacroBar() {
  const { macros } = useMacros();
  const { executeStoredMacro, pauseExecuteMacro, resumeExecuteMacro, cancelExecuteMacro } =
    useKeyboard();
  const { current, localRun, pending } = useMacroActivityStore();
  const { t } = useTranslation();
  const { canAdmin } = useKvmAccess();
  const { navigateTo } = useDeviceUiNavigation();
  const open = useUiStore(state => state.macroBarOpen);
  const setOpen = useUiStore(state => state.setMacroBarOpen);
  const setDisableVideoFocusTrap = useUiStore(state => state.setDisableVideoFocusTrap);
  const pinned = useSettingsStore(state => state.macroBarPinned);
  const setPinned = useSettingsStore(state => state.setMacroBarPinned);
  const ours = current?.executionId === localRun?.executionId && localRun?.kind === "macro";
  const paused = current?.phase === MacroPhase.PAUSED;

  // Stays up while the macro runs, for its pause and stop controls.
  const launched = useRef(false);
  useEffect(() => {
    if (!launched.current || pending || current) return;
    const timer = setTimeout(() => {
      launched.current = false;
      if (!useSettingsStore.getState().macroBarPinned) setOpen(false);
    }, FINISHED_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [pending, current, setOpen]);

  // Unpinned, a press anywhere else puts it away.
  const bar = useRef<HTMLDivElement>(null);
  const shown = open && !pinned;
  useEffect(() => {
    if (!shown) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Element | null;
      if (bar.current?.contains(target) || target?.closest("[data-macro-bar-toggle]")) return;
      setOpen(false);
    };
    // Capture: the video handles its own presses and may stop them.
    document.addEventListener("pointerdown", onPointerDown, true);
    return () => document.removeEventListener("pointerdown", onPointerDown, true);
  }, [shown, setOpen]);

  if (!open && !pinned) {
    return null;
  }

  return (
    <div
      ref={bar}
      className={cx(
        "mx-auto w-full px-4 bg-white dark:bg-slate-900 border-b border-b-slate-800/20 dark:border-b-slate-300/20",
        // Pinned, it takes its own row and the video scales to fit; otherwise
        // it is shown over the top of the video, which keeps its size.
        !pinned && "absolute inset-x-0 top-full z-20 shadow-md",
      )}
    >
      <div className="flex items-start gap-x-2 py-1.5">
        <div className="flex h-7 shrink-0 items-center gap-x-0.5">
          <LuCommand aria-hidden="true" className="h-4.5 w-4.5 text-slate-500" />
          <ListActionButton
            icon={LuPin}
            label={t(pinned ? "MacroBar.Unpin" : "MacroBar.Pin")}
            aria-pressed={pinned}
            className={cx(
              "h-7 w-7",
              pinned && "text-blue-700 dark:text-blue-400 [&_svg]:fill-current",
            )}
            onClick={() => {
              // Unpinned, it stays up until the next macro finishes.
              if (pinned) setOpen(true);
              setPinned(!pinned);
            }}
          />
        </div>
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          {macros.length === 0 && (
            <>
              <span className="text-xs text-slate-600 dark:text-slate-400">
                {t("MacroBar.Empty")}
              </span>
              {canAdmin && (
                <Button
                  size="XS"
                  theme="light"
                  text={t("MacroBar.Manage")}
                  onClick={() => {
                    setDisableVideoFocusTrap(true);
                    navigateTo("/settings/macros");
                  }}
                />
              )}
            </>
          )}
          {macros.map(macro => {
            const running = !!current && ours && localRun?.name === macro.name;
            const label = running
              ? `${macro.name} — ${t(paused ? "MacroActivity.Paused" : "MacroActivity.Running")}`
              : macro.name;
            return (
              <div key={macro.path} className="flex gap-1">
                <Button
                  aria-label={label}
                  size="XS"
                  theme={running ? "primary" : "light"}
                  text={label}
                  LeadingIcon={running ? (paused ? LuPlay : LuPause) : undefined}
                  loading={pending?.kind === "macro" && pending.name === macro.name}
                  onClick={() => {
                    if (running) return paused ? resumeExecuteMacro() : pauseExecuteMacro();
                    launched.current = true;
                    return executeStoredMacro(macro.path);
                  }}
                />
                {running && (
                  <Button
                    size="XS"
                    theme="danger"
                    text={t("Stop")}
                    LeadingIcon={LuSquare}
                    onClick={() => void cancelExecuteMacro()}
                  />
                )}
              </div>
            );
          })}
          {macros.length > 0 && canAdmin && (
            <Button
              aria-label={t("MacroBar.Add")}
              size="XS"
              theme="light"
              // Dashed and muted so it reads as "add one", not as another macro.
              className="border-dashed text-slate-500! dark:text-slate-400!"
              LeadingIcon={LuPlus}
              onClick={() => {
                setDisableVideoFocusTrap(true);
                navigateTo("/settings/macros/add");
              }}
            />
          )}
        </div>
      </div>
    </div>
  );
}
