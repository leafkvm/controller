import React from "react";

import Card from "@/components/Card";
import Radio from "@/components/Radio";
import { cx } from "@/tv";

interface Props {
  title: React.ReactNode;
  description: React.ReactNode;
  /** Shown at the end of the row, before `actions`. */
  icon?: React.ReactNode;
  /** Shown after the title. */
  badges?: React.ReactNode;
  /** Controls at the end of the row. They stay usable when `disabled`. */
  actions?: React.ReactNode;
  selected: boolean;
  /** Draws the selection grey: it is kept, but not the one in effect. */
  muted?: boolean;
  disabled?: boolean;
  /** The description explains a problem. */
  descriptionError?: boolean;
  /** Full text for a description that gets truncated. */
  descriptionTitle?: string;
  onSelect: () => void;
}

// One choice of a single-choice setting. The whole card is the control, not a
// <button>, because `actions` nest buttons inside it.
export function OptionCard({
  title,
  description,
  icon,
  badges,
  actions,
  selected,
  muted = false,
  disabled = false,
  descriptionError = false,
  descriptionTitle,
  onSelect,
}: Props) {
  return (
    <Card
      className={cx(
        // The outline is drawn inside, as on SelectMenuBasic, so it does
        // not cover Card's shadow (buttons get the same look from a border).
        "min-w-0 -outline-offset-1 transition-colors",
        selected &&
          (muted
            ? "-outline-offset-2 outline-2 outline-slate-400 dark:outline-slate-500"
            : "-outline-offset-2 outline-2 outline-blue-600 dark:outline-blue-400"),
        // Same hover colors as the "light" Button theme.
        disabled
          ? "cursor-not-allowed"
          : "cursor-pointer hover:bg-blue-50/80 dark:hover:bg-slate-700",
      )}
    >
      <div
        role="button"
        tabIndex={disabled ? -1 : 0}
        aria-pressed={selected}
        aria-disabled={disabled}
        onClick={disabled ? undefined : onSelect}
        onKeyDown={event => {
          if (disabled || event.target !== event.currentTarget) return;
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            onSelect();
          }
        }}
        className="flex items-center gap-x-3 rounded-sm px-3 py-2.5 focus:outline-hidden focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-blue-700"
      >
        {/* Shows the selection only: the whole row is the control, so the
            input is out of the tab order and clicks bubble to the row. */}
        <Radio
          size="SM"
          checked={selected}
          disabled={disabled}
          readOnly
          tabIndex={-1}
          aria-hidden
          className={cx("pointer-events-none", muted && "text-slate-400 dark:text-slate-500")}
        />
        <div className="min-w-0 flex-1 text-left">
          <div className="flex items-center gap-x-2">
            <span
              className={cx(
                "truncate text-sm font-semibold",
                disabled ? "text-slate-500 dark:text-slate-400" : "text-black dark:text-white",
              )}
            >
              {title}
            </span>
            {badges}
          </div>
          <div
            className={cx(
              "mt-0.5 truncate text-xs",
              descriptionError
                ? "text-red-600 dark:text-red-400"
                : "text-slate-500 dark:text-slate-400",
            )}
            title={descriptionTitle}
          >
            {description}
          </div>
        </div>
        {icon && <div className={cx("shrink-0", disabled && "opacity-50")}>{icon}</div>}
        {actions && <div className="flex shrink-0 items-center gap-1">{actions}</div>}
      </div>
    </Card>
  );
}
