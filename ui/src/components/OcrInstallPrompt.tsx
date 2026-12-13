import { useState } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowDownTrayIcon,
  CheckCircleIcon,
  InformationCircleIcon,
} from "@heroicons/react/24/outline";

import { Button } from "@/components/Button";
import Modal, { ModalCloseButton } from "@/components/Modal";
import TransferProgress from "@/components/TransferProgress";
import { OcrInstallPhase } from "@/api/gen/ocr_pb";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { useKvmAccess } from "@/hooks/useKvmClient";
import { promptOcrInstall, startOcrInstall, useOcrInstallPrompt } from "@/hooks/useOcrInstall";
import { useProperty } from "@/hooks/useProperty";
import { cx } from "@/tv";

/**
 * Shown instead of text recognition when its models are missing (offers to
 * install them, with full access) or being installed (follows the download).
 * Rendered once, by the device route.
 */
export default function OcrInstallPrompt() {
  const { t } = useTranslation();
  const { navigateTo } = useDeviceUiNavigation();
  const { canAdmin } = useKvmAccess();
  const reason = useOcrInstallPrompt(state => state.reason);
  const install = useProperty("ocrInstallState");
  const [starting, setStarting] = useState(false);

  const close = () => promptOcrInstall(null);
  const page = t("SettingsOcr.Title");
  const installed = install?.phase === OcrInstallPhase.INSTALLED;

  const openSettings = (
    <Button
      size="SM"
      theme="primary"
      text={t("TextRecognition.OpenSettings", { page })}
      onClick={() => {
        close();
        navigateTo("/settings/ocr");
      }}
    />
  );
  const closeButton = <Button size="SM" theme="light" text={t("Common.Close")} onClick={close} />;

  let Icon = InformationCircleIcon;
  let title: string;
  let text: string;
  let buttons: React.ReactNode;
  if (reason === "missing" && canAdmin) {
    Icon = ArrowDownTrayIcon;
    title = t("TextRecognition.InstallTitle");
    text = t("TextRecognition.InstallAsk");
    buttons = (
      <>
        <Button
          size="SM"
          theme="light"
          text={t("TextRecognition.NotNow")}
          onClick={close}
          disabled={starting}
        />
        <Button
          size="SM"
          theme="primary"
          text={t("TextRecognition.InstallNow")}
          loading={starting}
          onClick={async () => {
            setStarting(true);
            const outcome = await startOcrInstall();
            setStarting(false);
            // A failure is reported (toast).
            promptOcrInstall(outcome.ok ? "installing" : null);
          }}
        />
      </>
    );
  } else if (reason === "missing") {
    title = t("TextRecognition.NotInstalledTitle");
    text = t("TextRecognition.NotInstalledNoAccess", { page });
    buttons = closeButton;
  } else if (installed) {
    Icon = CheckCircleIcon;
    title = t("TextRecognition.InstallingTitle");
    text = t("TextRecognition.InstalledReady");
    buttons = closeButton;
  } else {
    title = t("TextRecognition.InstallingTitle");
    text = canAdmin
      ? t("TextRecognition.InstallingText", { page })
      : t("TextRecognition.InstallingNoAccess");
    buttons = (
      <>
        {closeButton}
        {canAdmin && openSettings}
      </>
    );
  }

  return (
    <Modal open={reason !== null} onClose={close}>
      <div className="mx-auto max-w-xl px-4 transition-all duration-300 ease-in-out">
        <div className="pointer-events-auto relative w-full overflow-hidden rounded-lg bg-white p-6 text-left align-middle shadow-xl transition-all dark:bg-slate-800">
          <ModalCloseButton onClick={close} />
          <div className="space-y-4">
            <div className="sm:flex sm:items-start">
              <div
                className={cx(
                  "mx-auto flex size-12 shrink-0 items-center justify-center rounded-full sm:mx-0 sm:size-10",
                  installed && reason === "installing" ? "bg-green-100" : "bg-blue-100",
                )}
              >
                <Icon
                  aria-hidden="true"
                  className={cx(
                    "size-6",
                    installed && reason === "installing" ? "text-green-600" : "text-blue-600",
                  )}
                />
              </div>
              <div className="mt-3 w-full min-w-0 text-center sm:mt-0 sm:ml-4 sm:pr-6 sm:text-left">
                <h2 className="text-lg leading-tight font-bold text-black dark:text-white">
                  {title}
                </h2>
                <div className="mt-2 space-y-3 text-sm leading-snug text-slate-600 dark:text-slate-400">
                  <p>{text}</p>
                  {reason === "installing" &&
                    install?.phase === OcrInstallPhase.DOWNLOADING &&
                    install.download && <TransferProgress progress={install.download} />}
                </div>
              </div>
            </div>
            <div className="flex justify-end gap-x-2">{buttons}</div>
          </div>
        </div>
      </div>
    </Modal>
  );
}
