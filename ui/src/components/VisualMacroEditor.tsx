import { useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuGripVertical, LuPlus, LuTrash2, LuX } from "react-icons/lu";

import { Button } from "@/components/Button";
import Card from "@/components/Card";
import Checkbox from "@/components/Checkbox";
import FieldLabel from "@/components/FieldLabel";
import InputField, { InputFieldWithLabel } from "@/components/InputField";
import { SelectMenuBasic } from "@/components/SelectMenuBasic";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import useKeyboardLayout from "@/hooks/useKeyboardLayout";
import { keys } from "@/keyboardMappings";
import { keyConstantName, type VisualMacroStep } from "@/lib/visualMacro";

interface KeyOption {
  value: string;
  label: string;
  displayLabel: string;
}

type VisualAction = Exclude<VisualMacroStep["action"], "comment">;

const actions: VisualAction[] = [
  "tap",
  "press",
  "release",
  "release_all",
  "wait",
  "speed",
  "print",
  "repeat",
  "mouse_move_to",
  "mouse_move_by",
  "mouse_click",
  "mouse_press",
  "mouse_release",
  "mouse_release_all",
  "mouse_scroll",
  "mouse_speed",
];

function newStep(action: VisualAction): VisualMacroStep {
  switch (action) {
    case "tap":
    case "press":
    case "release":
      return { action, keys: [] };
    case "release_all":
      return { action };
    case "wait":
      return { action, amount: 1000, unit: "ms" };
    case "speed":
      return { action, down: 50, up: 50 };
    case "print":
      return { action, message: "" };
    case "repeat":
      return { action, times: 3, steps: [] };
    case "mouse_move_to":
      return { action, x: 16384, y: 16384 };
    case "mouse_move_by":
      return { action, x: 0, y: 0 };
    case "mouse_scroll":
      return { action, x: 0, y: -1 };
    case "mouse_click":
    case "mouse_press":
    case "mouse_release":
      return { action, buttons: 1 };
    case "mouse_release_all":
      return { action };
    case "mouse_speed":
      return { action, down: 40, up: 50 };
  }
}

// An empty field label: puts a control without a label on the same line as
// the labelled fields next to it.
function LabelSpacer() {
  return (
    <div aria-hidden="true" className="invisible">
      <FieldLabel as="span" label={"\u00a0"} />
    </div>
  );
}

function KeyPicker({
  selected,
  options,
  onChange,
}: {
  selected: string[];
  options: KeyOption[];
  onChange: (keys: string[]) => void;
}) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");
  const search = useRef<HTMLInputElement>(null);
  const labels = new Map(options.map(option => [option.value, option.displayLabel]));
  const normalized = query.trim().toLowerCase();
  const rank = (option: KeyOption) =>
    option.value.toLowerCase() === normalized
      ? 0
      : option.label.toLowerCase().startsWith(normalized)
        ? 1
        : 2;
  const available = options
    .filter(
      option =>
        !selected.includes(option.value) &&
        `${option.label} ${option.value}`.toLowerCase().includes(normalized),
    )
    .sort((left, right) => rank(left) - rank(right));
  const add = (key: string) => {
    onChange([...selected, key]);
    search.current?.focus();
  };
  return (
    <div className="flex min-h-9 min-w-7 flex-1 flex-wrap items-center gap-1" data-macro-keys>
      {selected.map((key, index) => (
        <button
          key={`${key}:${index}`}
          type="button"
          aria-label={t("SettingsMacros.Visual.RemoveKey", { key: labels.get(key) ?? key })}
          title={labels.get(key) ?? key}
          className="inline-flex h-9 max-w-full items-center gap-1 rounded-sm bg-blue-50 px-2.5 text-[0.8125rem] text-blue-800 hover:bg-blue-100 focus:outline-hidden focus-visible:ring-2 focus-visible:ring-blue-700 dark:bg-blue-900/40 dark:text-blue-200 dark:hover:bg-blue-900/60"
          onClick={() => onChange(selected.filter((_, position) => position !== index))}
        >
          <span className="truncate">{labels.get(key) ?? key}</span>
          <LuX className="h-3 w-3 shrink-0" aria-hidden="true" />
        </button>
      ))}
      <Popover
        onOpenChange={open => {
          if (!open) setQuery("");
        }}
      >
        <PopoverTrigger asChild>
          <Button
            type="button"
            size="SM"
            theme="light"
            LeadingIcon={LuPlus}
            title={t("SettingsMacros.Visual.AddKey")}
            text={<span className="sr-only">{t("SettingsMacros.Visual.AddKey")}</span>}
          />
        </PopoverTrigger>
        <PopoverContent
          align="start"
          collisionPadding={8}
          aria-label={t("SettingsMacros.Visual.AddKey")}
          className="w-72 max-w-[calc(100vw-2rem)] bg-white p-2 text-slate-700 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200"
        >
          <InputField
            ref={search}
            type="search"
            size="SM"
            aria-label={t("SettingsMacros.Visual.SearchKeys")}
            placeholder={t("SettingsMacros.Visual.SearchKeys")}
            value={query}
            onChange={event => setQuery(event.target.value)}
            onKeyDown={event => {
              if (event.key === "Enter" && available[0]) {
                event.preventDefault();
                add(available[0].value);
              }
            }}
          />
          <div className="mt-2 max-h-60 overflow-y-auto">
            {available.map(option => (
              <button
                key={option.value}
                type="button"
                data-macro-key-option={option.value}
                className="block w-full rounded-sm px-2 py-1.5 text-left text-sm hover:bg-blue-50 focus-visible:bg-blue-50 focus-visible:outline-none dark:hover:bg-slate-800 dark:focus-visible:bg-slate-800"
                onClick={() => add(option.value)}
              >
                {option.label}
              </button>
            ))}
            {!available.length && (
              <p className="px-2 py-3 text-sm text-slate-500">
                {t("SettingsMacros.Visual.NoMatchingKeys")}
              </p>
            )}
          </div>
        </PopoverContent>
      </Popover>
    </div>
  );
}

function StepList({
  steps,
  onChange,
  options,
  depth = 0,
  path = "",
}: {
  steps: VisualMacroStep[];
  onChange: (steps: VisualMacroStep[]) => void;
  options: KeyOption[];
  depth?: number;
  path?: string;
}) {
  const { t } = useTranslation();
  const id = useId();
  const replace = (index: number, step: VisualMacroStep) =>
    onChange(steps.map((old, position) => (position === index ? step : old)));
  const visible = steps
    .map((step, index) => ({ step, index }))
    .filter(({ step }) => step.action !== "comment");
  const [dragging, setDragging] = useState<number | null>(null);
  const [dropTarget, setDropTarget] = useState<number | null>(null);
  const clearDrag = () => {
    setDragging(null);
    setDropTarget(null);
  };
  const move = (from: number, to: number, focus = false) => {
    if (from === to || to < 0 || to >= visible.length) return;
    const reordered = visible.map(({ step }) => step);
    reordered.splice(to, 0, reordered.splice(from, 1)[0]);
    let cursor = 0;
    onChange(steps.map(step => (step.action === "comment" ? step : reordered[cursor++])));
    if (focus) requestAnimationFrame(() => document.getElementById(`${id}-drag-${to}`)?.focus());
  };
  const insertionAt = (list: HTMLElement, y: number) => {
    const rows = list.querySelectorAll<HTMLElement>(":scope > [data-macro-step]");
    for (let position = 0; position < rows.length; position++) {
      const bounds = rows[position].getBoundingClientRect();
      if (y < bounds.top + bounds.height / 2) return position;
    }
    return rows.length;
  };
  return (
    <div
      // Steps are rows split by lines; only a repeat's nested steps are boxed.
      className="divide-y divide-slate-800/15 dark:divide-slate-300/15"
      data-macro-sequence={id}
      onDragOver={event => {
        event.stopPropagation();
        if (dragging === null) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "move";
        const position = insertionAt(event.currentTarget, event.clientY);
        setDropTarget(position === dragging || position === dragging + 1 ? null : position);
      }}
      onDragLeave={event => {
        event.stopPropagation();
        if (
          !(event.relatedTarget instanceof Node) ||
          !event.currentTarget.contains(event.relatedTarget)
        )
          setDropTarget(null);
      }}
      onDrop={event => {
        event.stopPropagation();
        if (
          dragging === null ||
          event.dataTransfer.getData("application/x-leafkvm-macro-step") !== `${id}/${dragging}`
        )
          return;
        event.preventDefault();
        const position = insertionAt(event.currentTarget, event.clientY);
        move(dragging, position > dragging ? position - 1 : position);
        clearDrag();
      }}
    >
      {visible.map(({ step, index }, visibleIndex) => {
        const number = `${path}${visibleIndex + 1}`;
        return (
          <div
            key={index}
            data-macro-step
            data-macro-list={id}
            data-macro-index={visibleIndex}
            className={`relative space-y-3 py-3 first:pt-0 ${dragging === visibleIndex ? "opacity-50" : ""}`}
          >
            {dropTarget === visibleIndex && (
              <div
                data-macro-insertion={visibleIndex}
                aria-hidden="true"
                className="pointer-events-none absolute -top-px right-0 left-0 z-10 h-0.5 -translate-y-1/2 rounded bg-blue-500"
              />
            )}
            {dropTarget === visible.length && visibleIndex === visible.length - 1 && (
              <div
                data-macro-insertion={visible.length}
                aria-hidden="true"
                className="pointer-events-none absolute right-0 bottom-0 left-0 z-10 h-0.5 rounded bg-blue-500"
              />
            )}
            <div className="flex items-start gap-2">
              <div className="shrink-0 space-y-1">
                <LabelSpacer />
                <button
                  type="button"
                  id={`${id}-drag-${visibleIndex}`}
                  draggable
                  aria-label={t("SettingsMacros.Visual.ReorderStep", { step: number })}
                  title={t("SettingsMacros.Visual.DragHint")}
                  className="inline-flex h-9 w-7 shrink-0 cursor-grab items-center justify-center rounded-sm text-slate-400 hover:bg-slate-100 hover:text-slate-700 focus:outline-hidden focus-visible:ring-2 focus-visible:ring-blue-700 active:cursor-grabbing dark:hover:bg-slate-700 dark:hover:text-slate-200"
                  onDragStart={event => {
                    event.stopPropagation();
                    event.dataTransfer.effectAllowed = "move";
                    event.dataTransfer.setData(
                      "application/x-leafkvm-macro-step",
                      `${id}/${visibleIndex}`,
                    );
                    setDragging(visibleIndex);
                  }}
                  onDragEnd={event => {
                    event.stopPropagation();
                    clearDrag();
                  }}
                  onKeyDown={event => {
                    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
                    event.preventDefault();
                    event.stopPropagation();
                    move(visibleIndex, visibleIndex + (event.key === "ArrowUp" ? -1 : 1), true);
                  }}
                >
                  <LuGripVertical className="h-4 w-4" aria-hidden="true" />
                </button>
              </div>
              <div className="flex min-w-0 flex-1 flex-wrap items-end gap-3">
                <SelectMenuBasic
                  id={`${id}-${index}-action`}
                  size="SM"
                  label={t("SettingsMacros.Visual.Action")}
                  className="max-w-full [&_select]:min-w-0"
                  value={step.action}
                  ariaLabel={t("SettingsMacros.Visual.ActionForStep", { step: number })}
                  options={actions.map(action => ({
                    value: action,
                    label: t(`SettingsMacros.Visual.Actions.${action}`),
                    disabled: action === "repeat" && depth >= 32,
                  }))}
                  onChange={event => replace(index, newStep(event.target.value as VisualAction))}
                />
                {"keys" in step && (
                  <div
                    role="group"
                    aria-labelledby={`${id}-${index}-keys`}
                    className="min-w-28 flex-1 space-y-1"
                  >
                    <div id={`${id}-${index}-keys`}>
                      <FieldLabel as="span" label={t("Keys")} />
                    </div>
                    <KeyPicker
                      selected={step.keys}
                      options={options}
                      onChange={selected => replace(index, { ...step, keys: selected })}
                    />
                  </div>
                )}
                {"buttons" in step && (
                  <div
                    role="group"
                    aria-labelledby={`${id}-${index}-buttons`}
                    className="min-w-0 max-w-full space-y-1"
                  >
                    <div id={`${id}-${index}-buttons`}>
                      <FieldLabel as="span" label={t("SettingsMacros.Visual.Buttons")} />
                    </div>
                    <div className="flex min-h-9 min-w-0 max-w-full flex-wrap items-center gap-x-3 gap-y-2">
                      {(
                        [
                          ["Left", 1],
                          ["Middle", 4],
                          ["Right", 2],
                        ] as const
                      ).map(([button, mask]) => (
                        <label
                          key={button}
                          className="inline-flex min-h-9 max-w-full cursor-pointer items-center gap-2 text-[0.8125rem] text-slate-700 dark:text-slate-200"
                        >
                          <Checkbox
                            size="SM"
                            className="shrink-0"
                            checked={!!(step.buttons & mask)}
                            onChange={event =>
                              replace(index, {
                                ...step,
                                buttons: event.target.checked
                                  ? step.buttons | mask
                                  : step.buttons & ~mask,
                              })
                            }
                          />
                          {t(`SettingsMacros.Visual.Mouse${button}`)}
                        </label>
                      ))}
                    </div>
                  </div>
                )}
                {"x" in step && (
                  <div className="grid w-64 max-w-full grid-cols-[repeat(auto-fit,minmax(min(100%,7rem),1fr))] items-end gap-2 [&_label]:whitespace-nowrap">
                    <InputFieldWithLabel
                      className="min-w-0 w-full"
                      id={`${id}-${index}-x`}
                      type="number"
                      min={step.action === "mouse_move_to" ? 0 : -127}
                      max={step.action === "mouse_move_to" ? 32767 : 127}
                      step={1}
                      size="SM"
                      label={t(
                        step.action === "mouse_scroll"
                          ? "SettingsMacros.Visual.ScrollX"
                          : "SettingsMacros.Visual.MouseX",
                      )}
                      value={step.x}
                      onChange={event => replace(index, { ...step, x: Number(event.target.value) })}
                    />
                    <InputFieldWithLabel
                      className="min-w-0 w-full"
                      id={`${id}-${index}-y`}
                      type="number"
                      min={step.action === "mouse_move_to" ? 0 : -127}
                      max={step.action === "mouse_move_to" ? 32767 : 127}
                      step={1}
                      size="SM"
                      label={t(
                        step.action === "mouse_scroll"
                          ? "SettingsMacros.Visual.ScrollY"
                          : "SettingsMacros.Visual.MouseY",
                      )}
                      value={step.y}
                      onChange={event => replace(index, { ...step, y: Number(event.target.value) })}
                    />
                  </div>
                )}
                {step.action === "wait" && (
                  <div className="flex w-48 max-w-full items-end gap-2 [&>div]:min-w-0">
                    <InputFieldWithLabel
                      className="min-w-0 w-full"
                      id={`${id}-${index}-wait`}
                      type="number"
                      min={0}
                      max={4294967295}
                      step={1}
                      size="SM"
                      label={t("SettingsMacros.Visual.Duration")}
                      value={step.amount}
                      onChange={event =>
                        replace(index, { ...step, amount: Number(event.target.value) })
                      }
                    />
                    <SelectMenuBasic
                      size="SM"
                      className="shrink-0"
                      value={step.unit}
                      ariaLabel={t("SettingsMacros.Visual.TimeUnit")}
                      options={[
                        { value: "ms", label: t("SettingsMacros.Visual.Milliseconds") },
                        { value: "s", label: t("SettingsMacros.Visual.Seconds") },
                      ]}
                      onChange={event =>
                        replace(index, { ...step, unit: event.target.value as "ms" | "s" })
                      }
                    />
                  </div>
                )}
                {(step.action === "speed" || step.action === "mouse_speed") && (
                  <div className="grid w-64 max-w-full grid-cols-2 items-end gap-2">
                    <InputFieldWithLabel
                      className="min-w-0 w-full"
                      id={`${id}-${index}-down`}
                      type="number"
                      min={0}
                      max={4294967295}
                      step={1}
                      size="SM"
                      label={t("SettingsMacros.Visual.DownTime")}
                      value={step.down}
                      onChange={event =>
                        replace(index, { ...step, down: Number(event.target.value) })
                      }
                    />
                    <InputFieldWithLabel
                      className="min-w-0 w-full"
                      id={`${id}-${index}-up`}
                      type="number"
                      min={0}
                      max={4294967295}
                      step={1}
                      size="SM"
                      label={t("SettingsMacros.Visual.UpTime")}
                      value={step.up}
                      onChange={event =>
                        replace(index, { ...step, up: Number(event.target.value) })
                      }
                    />
                  </div>
                )}
                {step.action === "print" && (
                  <div className="min-w-40 flex-1">
                    <InputFieldWithLabel
                      className="min-w-0 w-full"
                      id={`${id}-${index}-message`}
                      type="text"
                      size="SM"
                      label={t("SettingsMacros.Visual.Message")}
                      value={step.message}
                      onChange={event => replace(index, { ...step, message: event.target.value })}
                    />
                  </div>
                )}
                {step.action === "repeat" && (
                  <div className="w-32 max-w-full">
                    <InputFieldWithLabel
                      className="min-w-0 w-full"
                      id={`${id}-${index}-repeat`}
                      type="number"
                      min={0}
                      max={Number.MAX_SAFE_INTEGER}
                      step={1}
                      size="SM"
                      label={t("SettingsMacros.Visual.RepeatCount")}
                      value={step.times}
                      onChange={event =>
                        replace(index, { ...step, times: Number(event.target.value) })
                      }
                    />
                  </div>
                )}
              </div>
              <div className="shrink-0 space-y-1">
                <LabelSpacer />
                <Button
                  type="button"
                  size="SM"
                  theme="light"
                  LeadingIcon={LuTrash2}
                  className="text-red-500"
                  title={t("SettingsMacros.Visual.Delete")}
                  text={
                    <span className="sr-only">
                      {t("SettingsMacros.Visual.DeleteStep", { step: number })}
                    </span>
                  }
                  onClick={() => onChange(steps.filter((_, position) => position !== index))}
                />
              </div>
            </div>
            {step.action === "mouse_move_to" && (
              <p className="ml-9 text-xs text-slate-500">
                {t("SettingsMacros.Visual.AbsoluteCoordinates")}
              </p>
            )}
            {step.action === "repeat" && (
              <Card className="ml-9 w-auto p-3">
                <StepList
                  steps={step.steps}
                  options={options}
                  depth={depth + 1}
                  path={`${number}.`}
                  onChange={children => replace(index, { ...step, steps: children })}
                />
              </Card>
            )}
          </div>
        );
      })}
      <div className="flex justify-end pt-3 first:pt-0">
        <Button
          type="button"
          size="SM"
          theme="light"
          LeadingIcon={LuPlus}
          text={t(depth ? "SettingsMacros.Visual.AddNestedStep" : "SettingsMacros.Visual.AddStep")}
          onClick={() => onChange([...steps, newStep("tap")])}
        />
      </div>
    </div>
  );
}

export function VisualMacroEditor({
  steps,
  onChange,
}: {
  steps: VisualMacroStep[];
  onChange: (steps: VisualMacroStep[]) => void;
}) {
  const { selectedKeyboard } = useKeyboardLayout();
  const options = useMemo(() => {
    const names = new Map<string, string>();
    for (const name of Object.keys(keys)) {
      const constant = keyConstantName(name);
      if (!names.has(constant))
        names.set(
          constant,
          selectedKeyboard.keyDisplayMap[name] ||
            selectedKeyboard.modifierDisplayMap[name] ||
            name.replace(/^Key/, ""),
        );
    }
    return [...names].map(([value, label]) => ({
      value,
      label: `${label} (${value})`,
      displayLabel: label,
    }));
  }, [selectedKeyboard]);
  return <StepList steps={steps} onChange={onChange} options={options} />;
}
