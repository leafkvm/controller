import { ReactNode } from "react";

import { cx } from "@/tv";

/** An icon with a small activity dot on its corner, so that a button without
 * text does not change width when it lights up. */
export function DottedIcon({ dotClass, children }: { dotClass?: string; children: ReactNode }) {
  return (
    <span className="relative inline-flex">
      {children}
      {dotClass && (
        <span className={cx("absolute -top-0.5 -right-0.5 h-2 w-2 rounded-full", dotClass)} />
      )}
    </span>
  );
}
