import { useInterval } from "usehooks-ts";
import { useTranslation } from "react-i18next";

import { GridCard } from "@/components/Card";
import { DEVICE_API } from "@/ui.config";
import { deviceStatus } from "@/api/index";
import LoadingSpinner from "@components/LoadingSpinner";
import { cx } from "@/tv";

export default function RebootedRoute({ mode }: { mode: "reboot" | "reset" | "menu" }) {
  const { t } = useTranslation();
  // The boot menu waits on the device screen; the device comes back
  // once someone picks an entry there, so keep polling for it.
  const interval = 500;
  useInterval(
    () => {
      // /api/status is the one route that answers without a token: any
      // answer at all means the daemon is serving again, which is all
      // this poll asks. Rejections are the device still being down.
      deviceStatus(DEVICE_API, AbortSignal.timeout(interval * 2))
        .then(() => {
          // Force refresh page
          window.location.href = "/";
        })
        .catch(() => {
          // Still down; the next tick tries again.
        });
    },
    mode == "reboot" || mode == "menu" ? interval : null,
  );

  return (
    <div className="isolate flex h-full w-full items-center justify-center">
      <GridCard cardClassName="relative mx-auto max-w-md text-left pointer-events-auto">
        <div className="p-10">
          <div className="flex min-h-35 flex-col items-start justify-start space-y-4 text-left">
            <div className="text-left">
              <h2 className="text-xl font-extrabold text-black dark:text-white">
                {mode == "reset" && t("Rebooted.ResetInProgress")}
                {mode == "reboot" && t("Rebooted.RebootInProgress")}
                {mode == "menu" && t("Rebooted.BootMenuInProgress")}
                {(mode == "reboot" || mode == "menu") && (
                  <LoadingSpinner className={cx("ml-1 inline h-4 w-4 align-baseline")} />
                )}
              </h2>
              {mode == "reboot" && (
                <p className="mb-4 text-sm text-slate-600 dark:text-slate-400">
                  {t("Rebooted.PageRefreshNotice")}
                </p>
              )}
              {mode == "menu" && (
                <p className="mb-4 text-sm text-slate-600 dark:text-slate-400">
                  {t("Rebooted.BootMenuNotice")}
                </p>
              )}
              {mode == "reset" && (
                <p className="mb-4 text-sm text-slate-600 dark:text-slate-400">
                  {t("Rebooted.ManualStatusCheck")}
                </p>
              )}
            </div>
          </div>
        </div>
      </GridCard>
    </div>
  );
}
