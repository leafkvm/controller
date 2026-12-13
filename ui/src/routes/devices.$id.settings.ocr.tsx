import { useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@components/Button";
import { ConfirmDialog } from "@components/ConfirmDialog";
import Fieldset from "@components/Fieldset";
import InputField from "@components/InputField";
import LoadingSpinner from "@components/LoadingSpinner";
import { SettingsPageHeader } from "@components/SettingsPageheader";
import TransferProgress from "@components/TransferProgress";
import { OcrInstallPhase, type OcrInstallState } from "@/api/gen/ocr_pb";
import { request } from "@/hooks/useKvmClient";
import { startOcrInstall } from "@/hooks/useOcrInstall";
import { useProperty } from "@/hooks/useProperty";
import notifications from "@/notifications";
import { cx } from "@/tv";

import { SettingsItem } from "./devices.$id.settings";

/** Settings > OCR: the models text recognition runs, installed by
 * download. Laid out as the Tailscale installer is: actions, source,
 * status. */
export default function SettingsOcrRoute() {
  const { t } = useTranslation();
  const state = useProperty("ocrInstallState");
  // The URL the user typed; until then the field shows where the models
  // came from (the default when none is recorded).
  const [edited, setEdited] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [confirmingRemove, setConfirmingRemove] = useState(false);
  const [removing, setRemoving] = useState(false);

  const phase = state?.phase;
  const running = phase === OcrInstallPhase.DOWNLOADING;
  const installed = phase === OcrInstallPhase.INSTALLED;
  const defaultUrl = state?.defaultUrl ?? "";
  const url = edited ?? (state?.sourceUrl || defaultUrl);
  const trimmed = url.trim();

  const install = async () => {
    setStarting(true);
    // The default goes as none: the device's own choice.
    const outcome = await startOcrInstall(trimmed === defaultUrl ? "" : trimmed);
    setStarting(false);
    if (outcome.ok) notifications.success(t("SettingsOcr.InstallStarted"));
  };

  const cancel = async () => {
    setCancelling(true);
    const outcome = await request({ case: "cancelOcrInstall", value: {} });
    setCancelling(false);
    if (outcome.ok) notifications.success(t("SettingsOcr.InstallCancelled"));
  };

  const remove = async () => {
    setRemoving(true);
    const outcome = await request({ case: "removeOcrModels", value: {} });
    setRemoving(false);
    setConfirmingRemove(false);
    if (outcome.ok) notifications.success(t("SettingsOcr.Removed"));
  };

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsOcr.Title")}
        description={t("SettingsOcr.Description")}
      />
      <Fieldset className="space-y-4">
        <div className="flex flex-wrap gap-2">
          {running ? (
            <Button
              size="SM"
              theme="danger"
              text={t("SettingsOcr.Cancel")}
              loading={cancelling}
              onClick={() => void cancel()}
            />
          ) : (
            <Button
              size="SM"
              theme="primary"
              text={t(installed ? "SettingsOcr.Reinstall" : "SettingsOcr.Install")}
              loading={starting}
              disabled={state === undefined}
              onClick={() => void install()}
            />
          )}
          <Button
            size="SM"
            theme="lightDanger"
            text={t("SettingsOcr.Remove")}
            disabled={running || starting || state === undefined}
            onClick={() => setConfirmingRemove(true)}
          />
        </div>

        <div className="space-y-2">
          <SettingsItem
            title={t("SettingsOcr.DownloadSource")}
            description={t("SettingsOcr.DownloadSourceDescription")}
          />
          <InputField
            size="SM"
            type="url"
            aria-label={t("SettingsOcr.DownloadSource")}
            placeholder={defaultUrl}
            value={url}
            disabled={starting || running}
            onChange={e => setEdited(e.target.value)}
          />
        </div>

        <div className="space-y-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-slate-700 dark:text-slate-200">
            <span>
              {t("SettingsOcr.Status")}: {describe(state, t)}
            </span>
            {running && <LoadingSpinner className={cx("ml-1 inline h-4 w-4 align-baseline")} />}
          </div>

          {running && state?.download ? (
            <div className="space-y-1 rounded-md bg-slate-900/5 p-3 text-sm text-slate-900 dark:bg-slate-50/5 dark:text-slate-50">
              <div className="mb-1 text-xs break-all text-slate-600 dark:text-slate-300">
                {state.fileIndex
                  ? t("SettingsOcr.Downloading", {
                      index: state.fileIndex,
                      count: state.fileCount,
                      name: state.fileName,
                    })
                  : t("SettingsOcr.Preparing")}
              </div>
              <TransferProgress progress={state.download} />
            </div>
          ) : null}

          {phase === OcrInstallPhase.FAILED && state?.error ? (
            <div className="text-sm break-all text-red-600 dark:text-red-400">{state.error}</div>
          ) : null}
        </div>
      </Fieldset>
      <ConfirmDialog
        open={confirmingRemove}
        onClose={() => setConfirmingRemove(false)}
        variant="danger"
        title={t("SettingsOcr.RemoveConfirmTitle")}
        description={t("SettingsOcr.RemoveConfirmText")}
        confirmText={t("SettingsOcr.RemoveConfirm")}
        isConfirming={removing}
        onConfirm={() => void remove()}
      />
    </div>
  );
}

/** The status, as the Tailscale installer words its own. */
function describe(
  state: OcrInstallState | undefined,
  t: ReturnType<typeof useTranslation>["t"],
): string {
  switch (state?.phase) {
    case undefined:
      return t("SettingsOcr.StatusUnknown");
    case OcrInstallPhase.INSTALLED:
      return t("SettingsOcr.Installed");
    case OcrInstallPhase.DOWNLOADING:
      return t("SettingsOcr.StatusDownloading");
    case OcrInstallPhase.FAILED:
      return t("SettingsOcr.FailedNoReason");
    default:
      return t("SettingsOcr.NotInstalled");
  }
}
