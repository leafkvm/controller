import toast, { Toast, Toaster, useToasterStore } from "react-hot-toast";
import React, { useEffect } from "react";
import { createPortal } from "react-dom";
import { CheckCircleIcon, InformationCircleIcon, XCircleIcon } from "@heroicons/react/20/solid";

import Card from "@/components/Card";

interface NotificationOptions {
  duration?: number;
  /** A toast with the same id replaces the one showing instead of
   * stacking up next to it. */
  id?: string;
}

const ToastContent = ({
  icon,
  message,
  detail,
  progress,
  t,
}: {
  icon: React.ReactNode;
  message: string;
  detail?: string;
  progress?: { current: number; total: number };
  t: Toast;
}) => {
  const percent = progress
    ? Math.min(100, Math.max(0, (progress.current / progress.total) * 100))
    : 0;

  return (
    <Card
      className={`${t.visible ? "animate-enter" : "animate-leave"} pointer-events-auto z-30 shadow-xl! ${progress ? "w-[min(24rem,calc(100vw-2rem))]" : "w-full max-w-sm"}`}
    >
      <div className="flex items-center gap-x-2 p-2.5 px-2">
        {icon}
        <div className={progress ? "min-w-0 flex-1" : "min-w-0"}>
          <p className="max-h-48 overflow-y-auto text-sm font-medium whitespace-pre-wrap break-words text-gray-900 dark:text-gray-100">
            {message}
          </p>
          {detail && (
            <p className="text-[0.8125rem] break-words text-gray-600 dark:text-gray-400">
              {detail}
            </p>
          )}
          {progress && (
            <div className="mt-2 space-y-1.5">
              <div
                role="progressbar"
                aria-label={message}
                aria-valuemin={0}
                aria-valuemax={progress.total}
                aria-valuenow={progress.current}
                className="h-2.5 w-full overflow-hidden rounded-sm bg-slate-200 dark:bg-slate-700"
              >
                <div
                  className="h-full bg-blue-700 transition-[width] duration-300 ease-out motion-reduce:transition-none dark:bg-blue-500"
                  style={{ width: `${percent}%` }}
                />
              </div>
              <div className="flex justify-between text-xs tabular-nums text-slate-600 dark:text-slate-400">
                <span>
                  {progress.current.toLocaleString()} / {progress.total.toLocaleString()}
                </span>
                <span>{Math.round(percent)}%</span>
              </div>
            </div>
          )}
        </div>
      </div>
    </Card>
  );
};

const notifications = {
  progress: (message: string, current: number, total: number, options?: NotificationOptions) =>
    toast.custom(
      t => (
        <ToastContent
          icon={
            <InformationCircleIcon className="w-5 h-5 shrink-0 text-blue-500 dark:text-blue-400" />
          }
          message={message}
          progress={{ current, total }}
          t={t}
        />
      ),
      { duration: 4000, ...options },
    ),
  info: (message: string, options?: NotificationOptions) => {
    return toast.custom(
      t => (
        <ToastContent
          icon={
            <InformationCircleIcon className="w-5 h-5 shrink-0 text-blue-500 dark:text-blue-400" />
          }
          message={message}
          t={t}
        />
      ),
      { duration: 4000, ...options },
    );
  },
  success: (message: string, options?: NotificationOptions) => {
    return toast.custom(
      t => (
        <ToastContent
          icon={<CheckCircleIcon className="w-5 h-5 text-green-500 dark:text-green-400" />}
          message={message}
          t={t}
        />
      ),
      { duration: 2000, ...options },
    );
  },

  error: (message: string, options?: NotificationOptions) => {
    return toast.custom(
      t => (
        <ToastContent
          icon={<XCircleIcon className="w-5 h-5 text-red-500 dark:text-red-400" />}
          message={message}
          t={t}
        />
      ),
      { duration: 2000, ...options },
    );
  },

  /** A failure: a heading, and the error text under it. Shown longer
   * than a success, so there is time to read it. */
  failure: (message: string, detail: string, options?: NotificationOptions) => {
    return toast.custom(
      t => (
        <ToastContent
          icon={<XCircleIcon className="w-5 h-5 shrink-0 text-red-500 dark:text-red-400" />}
          message={message}
          detail={detail}
          t={t}
        />
      ),
      { duration: 6000, ...options },
    );
  },
};

function useMaxToasts(max: number) {
  const { toasts } = useToasterStore();

  useEffect(() => {
    toasts
      .filter(t => t.visible) // Only consider visible toasts
      .filter((_, i) => i >= max) // Is toast index over limit?
      .forEach(t => toast.dismiss(t.id)); // Dismiss – Use toast.remove(t.id) for no exit animation
  }, [toasts, max]);
}

/** Holds the one Toaster. Fullscreen shows only what is inside the fullscreen
 * element, so this node moves in there and back. Not a second Toaster: when one
 * unmounts, react-hot-toast drops the first subscriber of its store rather than
 * its own, which leaves the other one frozen with its toasts on screen. */
const toastHost = document.createElement("div");

export function Notifications({
  max = 10,
  ...props
}: React.ComponentProps<typeof Toaster> & {
  max?: number;
}) {
  useMaxToasts(max);

  useEffect(() => {
    const placeHost = () => (document.fullscreenElement ?? document.body).append(toastHost);
    placeHost();
    document.addEventListener("fullscreenchange", placeHost);
    return () => {
      document.removeEventListener("fullscreenchange", placeHost);
      toastHost.remove();
    };
  }, []);

  // Above the status line.
  return createPortal(
    <Toaster position="bottom-center" containerStyle={{ bottom: 36 }} {...props} />,
    toastHost,
  );
}

// eslint-disable-next-line react-refresh/only-export-components
export default Object.assign(Notifications, {
  info: notifications.info,
  progress: notifications.progress,
  success: notifications.success,
  error: notifications.error,
  failure: notifications.failure,
});
