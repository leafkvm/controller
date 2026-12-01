import { useEffect, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/Button";
import FieldLabel from "@/components/FieldLabel";
import { FieldError, InputFieldWithLabel } from "@/components/InputField";
import { RhaiMacroEditor } from "@/components/RhaiMacroEditor";
import { VisualMacroEditor } from "@/components/VisualMacroEditor";
import { useMacros } from "@/hooks/useMacros";
import { useMacroValidation } from "@/hooks/useMacroValidation";
import {
  generateVisualMacro,
  isVisualMacroValid,
  parseVisualMacro,
  type VisualMacroStep,
} from "@/lib/visualMacro";
import { validateMacroName } from "@/lib/macros";

interface Props {
  initialName: string;
  initialScript: string;
  onSubmit: (name: string, script: string) => Promise<void>;
  onCancel: () => void;
  isSubmitting?: boolean;
  submitText?: string;
}

export function MacroForm({
  initialName,
  initialScript,
  onSubmit,
  onCancel,
  isSubmitting = false,
  submitText,
}: Props) {
  const { t } = useTranslation();
  const { macros } = useMacros();
  const tabsId = useId();
  const [name, setName] = useState(initialName);
  const [nameEdited, setNameEdited] = useState(false);
  const [script, setScript] = useState(initialScript);
  const [error, setError] = useState<string | null>(null);
  const nameError =
    nameEdited || name !== initialName ? validateMacroName(name, macros, initialName) : null;
  const parsed = useMemo(() => parseVisualMacro(script), [script]);
  const [mode, setMode] = useState<"visual" | "code">(() =>
    parseVisualMacro(initialScript) ? "visual" : "code",
  );
  const [steps, setSteps] = useState<VisualMacroStep[]>(
    () => parseVisualMacro(initialScript) ?? [],
  );
  const validation = useMacroValidation(script);
  const invalidVisual = mode === "visual" && !isVisualMacroValid(steps);
  const validationStatus = invalidVisual ? "invalid" : validation.status;
  // The save button shows the last finished check, so it keeps its look
  // while the next one runs.
  const [checkedStatus, setCheckedStatus] = useState(validationStatus);
  if (validationStatus !== "checking" && validationStatus !== checkedStatus)
    setCheckedStatus(validationStatus);
  const changeScript = (source: string) => {
    setScript(source);
    setError(null);
  };
  const changeSteps = (next: VisualMacroStep[]) => {
    setSteps(next);
    changeScript(generateVisualMacro(next));
  };
  const switchMode = (next: "visual" | "code") => {
    if (next === "visual") {
      if (parsed === null) return;
      setSteps(parsed);
    }
    setMode(next);
  };

  const save = async () => {
    if (isSubmitting || validationStatus !== "valid") return;
    setNameEdited(true);
    const validation = validateMacroName(name, macros, initialName);
    if (validation) return;
    try {
      await onSubmit(name.trim(), script);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  // Saving while the check runs waits for it: the button stays usable and
  // only spins once clicked. An invalid result disables it without saving.
  const latestSave = useRef(save);
  const awaitingCheck = useRef<(() => void)[]>([]);
  useEffect(() => {
    latestSave.current = save;
  });
  useEffect(() => {
    if (validationStatus === "checking") return;
    const waiting = awaitingCheck.current;
    awaitingCheck.current = [];
    waiting.forEach(resolve => resolve());
  }, [validationStatus]);
  const requestSave = () =>
    validationStatus === "checking"
      ? new Promise<void>(resolve => awaitingCheck.current.push(resolve)).then(() =>
          latestSave.current(),
        )
      : save();

  return (
    <div
      className="space-y-4"
      onKeyDown={event => {
        if (event.key === "Escape") event.stopPropagation();
      }}
    >
      <InputFieldWithLabel
        type="text"
        label={t("SettingsMacros.Form.NameLabel")}
        placeholder={t("SettingsMacros.Form.NamePlaceholder")}
        value={name}
        error={nameError}
        onChange={event => {
          setName(event.target.value);
          setNameEdited(true);
          setError(null);
        }}
      />

      <div className="space-y-1">
        <FieldLabel as="span" label={t("SettingsMacros.Form.ScriptLabel")} />
        <div
          role="tablist"
          aria-label={t("SettingsMacros.Visual.EditorMode")}
          className="flex gap-4 border-b border-slate-800/20 dark:border-slate-300/20"
          onKeyDown={event => {
            if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
            event.preventDefault();
            const next = mode === "visual" ? "code" : "visual";
            if (next === "visual" && parsed === null) return;
            switchMode(next);
            document.getElementById(`${tabsId}-${next}`)?.focus();
          }}
        >
          {(
            [
              ["visual", t("SettingsMacros.Visual.VisualMode")],
              ["code", t("SettingsMacros.Visual.ScriptMode")],
            ] as const
          ).map(([tab, label]) => (
            <button
              key={tab}
              type="button"
              role="tab"
              id={`${tabsId}-${tab}`}
              aria-selected={mode === tab}
              aria-controls={`${tabsId}-panel`}
              tabIndex={mode === tab ? 0 : -1}
              disabled={tab === "visual" && parsed === null && mode !== "visual"}
              onClick={() => switchMode(tab)}
              className="-mb-px cursor-pointer border-b-2 border-transparent px-1 py-2 text-[0.8125rem] font-medium text-slate-600 hover:border-slate-400 hover:text-slate-900 focus:outline-hidden focus-visible:ring-2 focus-visible:ring-blue-700 disabled:cursor-not-allowed disabled:opacity-50 disabled:hover:border-transparent aria-selected:border-blue-700 aria-selected:text-blue-700 dark:text-slate-400 dark:hover:text-white dark:aria-selected:border-blue-400 dark:aria-selected:text-blue-400"
            >
              {label}
            </button>
          ))}
        </div>
        <div
          role="tabpanel"
          id={`${tabsId}-panel`}
          aria-labelledby={`${tabsId}-${mode}`}
          className="pt-3"
        >
          {mode === "code" && parsed === null && (
            <p role="status" className="mb-3 text-sm text-slate-600 dark:text-slate-400">
              {t("SettingsMacros.Visual.CodeOnly")}
            </p>
          )}
          {mode === "visual" ? (
            <VisualMacroEditor steps={steps} onChange={changeSteps} />
          ) : (
            <RhaiMacroEditor value={script} onChange={changeScript} validation={validation} />
          )}
        </div>
        {mode === "visual" && (invalidVisual || validation.error) && (
          <FieldError
            error={invalidVisual ? t("SettingsMacros.Visual.InvalidValues") : validation.error}
          />
        )}
      </div>

      {error && <FieldError error={error} />}
      <div className="flex gap-2">
        <Button
          size="SM"
          theme={checkedStatus === "invalid" || Boolean(nameError) ? "light" : "primary"}
          text={
            isSubmitting
              ? t("SettingsMacros.Form.Saving")
              : (submitText ?? t("SettingsMacros.Form.Save"))
          }
          disabled={isSubmitting || checkedStatus === "invalid" || Boolean(nameError)}
          loading={isSubmitting}
          onClick={requestSave}
        />
        <Button size="SM" theme="light" text={t("SettingsMacros.Form.Cancel")} onClick={onCancel} />
      </div>
    </div>
  );
}
