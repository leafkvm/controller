// The progress of a download the device runs (TransferProgress,
// common.proto: an image into storage, a firmware update, a VPN package):
// a bar, then "x of y · speed · time left", why it is reconnecting, or,
// given `error`, why it failed. `children` go at the end of that line.
import { type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import type { TransferProgress as Progress } from "@/api/gen/common_pb";
import { cx } from "@/tv";
import { formatters } from "@/utils";

export default function TransferProgress({
  progress,
  error,
  children,
}: {
  progress: Progress | undefined;
  error?: string | null;
  children?: ReactNode;
}) {
  const { t } = useTranslation();
  const received = Number(progress?.received ?? 0);
  const total = progress?.total !== undefined ? Number(progress.total) : null;
  const speed = Number(progress?.bytesPerSecond ?? 0);
  const retrying = progress?.retrying;
  const percent = total ? Math.min(100, (received / total) * 100) : null;

  function timeLeft(seconds: number): string {
    if (seconds < 60) return t("TransferProgress.secondsLeft", { count: Math.ceil(seconds) });
    const minutes = Math.ceil(seconds / 60);
    if (minutes < 60) return t("TransferProgress.minutesLeft", { count: minutes });
    return t("TransferProgress.hoursLeft", {
      hours: Math.floor(minutes / 60),
      minutes: minutes % 60,
    });
  }

  return (
    <div className="space-y-1.5">
      <div className="h-1.5 w-full overflow-hidden rounded-full bg-slate-200 dark:bg-slate-700">
        <div
          className={cx("h-1.5 rounded-full transition-all duration-500 ease-linear", {
            "bg-blue-700 dark:bg-blue-500": !error && !retrying,
            "bg-amber-500 dark:bg-amber-400": !error && retrying,
            "bg-red-500 dark:bg-red-400": error,
            // No size yet: a busy bar rather than a fraction.
            "animate-pulse opacity-60": percent === null && !error,
          })}
          style={{ width: `${percent ?? 100}%` }}
        />
      </div>
      <div className="flex items-center gap-x-2 text-xs text-slate-600 dark:text-slate-400">
        <span className="shrink-0 tabular-nums">
          {total !== null
            ? t("TransferProgress.progress", {
                received: formatters.bytes(received),
                total: formatters.bytes(total),
              })
            : formatters.bytes(received)}
        </span>
        {error || retrying ? (
          <span
            className={cx("min-w-0 truncate", {
              "text-red-600 dark:text-red-400": error,
              "text-amber-600 dark:text-amber-400": !error,
            })}
            title={error ?? retrying}
          >
            {error ?? t("TransferProgress.reconnecting", { error: retrying })}
          </span>
        ) : (
          speed > 0 && (
            <span className="ml-auto flex shrink-0 gap-x-2.5 tabular-nums">
              <span>{`${formatters.bytes(speed)}/s`}</span>
              {total !== null && <span>{timeLeft((total - received) / speed)}</span>}
            </span>
          )
        )}
        {children && <div className="ml-auto flex shrink-0 gap-x-1">{children}</div>}
      </div>
    </div>
  );
}
