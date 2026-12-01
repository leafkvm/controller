import { ReactNode } from "react";

import { cx } from "@/tv";

import LoadingSpinner from "./LoadingSpinner";

export function SettingsPageHeader({
  title,
  description,
  loading,
}: {
  title: string | ReactNode;
  description?: string | ReactNode;
  loading?: boolean;
}) {
  return (
    <div className="select-none">
      <h2 className=" text-xl font-extrabold text-black dark:text-white">
        {title} {loading && <LoadingSpinner className={cx("h-4 w-4 inline align-baseline")} />}
      </h2>
      <div className="text-sm text-black dark:text-slate-300">{description}</div>
    </div>
  );
}
