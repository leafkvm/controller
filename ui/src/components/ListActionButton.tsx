import React from "react";

import { cx } from "@/tv";

interface Props extends Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, "children"> {
  icon: React.ComponentType<{ className?: string }>;
  /** The accessible name, also the tooltip. */
  label: string;
  /** Red, for removing the entry. */
  danger?: boolean;
}

// A row action in a list (edit, copy, delete): no outline, a light fill on
// hover.
export function ListActionButton({ icon: Icon, label, danger = false, className, ...rest }: Props) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      {...rest}
      className={cx(
        "flex h-8 w-8 items-center justify-center rounded-sm transition-all duration-200 focus:outline-hidden focus-visible:ring-2 disabled:pointer-events-none disabled:opacity-50",
        danger
          ? "text-red-600 hover:bg-red-100 hover:text-red-700 focus-visible:ring-red-700 dark:text-red-400 dark:hover:bg-red-950/40 dark:hover:text-red-300"
          : "text-slate-600 hover:bg-blue-100 hover:text-blue-800 focus-visible:ring-blue-700 dark:text-slate-300 dark:hover:bg-slate-600 dark:hover:text-white",
        className,
      )}
    >
      <Icon className="h-4 w-4 shrink-0" />
    </button>
  );
}
