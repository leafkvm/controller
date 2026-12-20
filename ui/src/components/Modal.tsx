import React from "react";
import { useTranslation } from "react-i18next";
import { LuX } from "react-icons/lu";
import { Dialog, DialogBackdrop, DialogPanel } from "@headlessui/react";
import { useDismissableLayerSurface } from "@radix-ui/react-dismissable-layer";

import { Button } from "@components/Button";
import { cx } from "@/tv";

/**
 * The X in a dialog's top right corner, the one way to dismiss it (no
 * Cancel buttons). Its panel must be `relative`.
 */
export function ModalCloseButton({ onClick }: { onClick: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="absolute top-3 right-3 z-10" title={t("Common.Close")}>
      <Button size="XS" theme="blank" LeadingIcon={LuX} onClick={onClick} />
    </div>
  );
}

const Modal = React.memo(function Modal({
  children,
  className,
  open,
  onClose,
}: {
  children: React.ReactNode;
  className?: string;
  open: boolean;
  onClose: () => void;
}) {
  // Radix popovers (pickers inside settings pages) defer their dismiss to
  // the click and skip it when the app stopped that click, which this
  // modal and the device route's wrapper both do. Presses on a surface
  // dismiss them anyway.
  const dismissableSurface = useDismissableLayerSurface();
  return (
    <Dialog
      open={open}
      onClose={onClose}
      className="relative z-20"
      onKeyDown={event => {
        // Escape closes the innermost modal only. Left to Headless UI, it
        // closes the settings under a dialog as well. React events bubble
        // through portals, so stopping one here keeps it from the outer
        // modal's handler; Headless UI skips a default-prevented one.
        if (event.key !== "Escape" || event.defaultPrevented) return;
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }}
    >
      <DialogBackdrop
        transition
        className="fixed inset-0 bg-gray-500/75 transition-opacity data-closed:opacity-0 data-enter:duration-500 data-leave:duration-200 data-enter:ease-out data-leave:ease-in dark:bg-slate-900/90"
      />
      <div
        className="fixed inset-0 z-20 w-screen overflow-y-auto"
        style={{
          scrollbarGutter: "stable",
        }}
      >
        <div className="flex min-h-full items-end justify-center p-4 text-center md:items-baseline md:p-4">
          <DialogPanel
            transition
            className={cx(
              "pointer-events-none relative w-full md:my-8 md:mt-[10vh]!",
              "transform transition-all data-closed:translate-y-8 data-closed:opacity-0 data-enter:duration-500 data-leave:duration-200 data-enter:ease-out data-leave:ease-in",
              className,
            )}
          >
            <div
              ref={dismissableSurface}
              className="pointer-events-auto inline-block w-full text-left"
            >
              <div className="flex justify-center" onClick={onClose}>
                <div className="pointer-events-none w-full" onClick={e => e.stopPropagation()}>
                  {children}
                </div>
              </div>
            </div>
          </DialogPanel>
        </div>
      </div>
    </Dialog>
  );
});

export default Modal;
