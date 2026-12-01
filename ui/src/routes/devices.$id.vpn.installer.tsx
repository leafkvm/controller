import { useState } from "react";
import { useLocation } from "react-router";
import { useTranslation } from "react-i18next";
import { LuArrowLeft } from "react-icons/lu";

import { Button } from "@components/Button";
import Fieldset from "@components/Fieldset";
import LoadingSpinner from "@components/LoadingSpinner";
import { SearchableSelect } from "@components/SearchableSelect";
import TransferProgress from "@components/TransferProgress";
import { cx } from "@/tv";
import notifications from "@/notifications";
import { SettingsItem } from "@routes/devices.$id.settings";
import { SettingsPageHeader } from "@components/SettingsPageheader";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { TailscaleDownloadSource, VpnInstallPhase, type VpnInstallState } from "@/api/gen/vpn_pb";
import { request } from "@/hooks/useKvmClient";
import { useProperty } from "@/hooks/useProperty";
import { showTailscaleAcceleration } from "@/lib/tailscale";

interface VpnInstallerProps {
  type: string;
}

type InstallSource = "official" | "accelerated" | "custom";

// The old status was a nested discriminated union
// (`status.status.status`, with the byte counts inside the "downloading"
// arm). `VpnInstallState` is flat: a phase enum plus fields that are only
// meaningful in some phases. There is no "fetching_url" phase any more.
function describeStatus(state: VpnInstallState | undefined): string {
  if (!state) return "Unknown";
  const versionSuffix = state.version ? ` (version: ${state.version})` : "";

  switch (state.phase) {
    case VpnInstallPhase.IDLE:
      return "Idle";
    case VpnInstallPhase.DOWNLOADING:
      return "Downloading" + versionSuffix;
    case VpnInstallPhase.EXTRACTING:
      return "Extracting" + versionSuffix;
    case VpnInstallPhase.INSTALLING:
      return "Installing" + versionSuffix;
    case VpnInstallPhase.COMPLETED:
      return "Completed" + versionSuffix;
    case VpnInstallPhase.FAILED:
      return state.error ? `Failed: ${state.error}` : "Failed";
    default:
      return "Unknown";
  }
}

export default function VpnInstallerRoute({ type: _type }: VpnInstallerProps) {
  const location = useLocation();
  const { t, i18n } = useTranslation();
  const { navigateTo } = useDeviceUiNavigation();
  const [customUrl, setCustomUrl] = useState("");
  const [isStarting, setIsStarting] = useState(false);
  const [isCancelling, setIsCancelling] = useState(false);
  const [sourceChoice, setSourceChoice] = useState<InstallSource>();
  const timezone = useProperty("timezoneConfig")?.timezone;
  const language = useProperty("language");
  const wlan = useProperty("wlanConfig");
  const showAcceleration = showTailscaleAcceleration(
    timezone,
    language?.preferredLanguage ?? i18n.resolvedLanguage,
    wlan?.country ?? wlan?.autodetectedCountry,
  );
  // Until the user chooses, follow availability as device properties arrive.
  const downloadSource =
    sourceChoice === "accelerated" && !showAcceleration
      ? "official"
      : (sourceChoice ?? (showAcceleration ? "accelerated" : "official"));
  const sourceOptions: { id: InstallSource; label: string }[] = [
    { id: "official", label: t("SettingsVpn.DownloadSourceOfficial") },
    ...(showAcceleration
      ? [{ id: "accelerated" as const, label: t("SettingsVpn.DownloadSourceAccelerated") }]
      : []),
  ];

  // Broadcast as the installer advances — the old 500 ms
  // `getVpnInstallStatus` poll is gone.
  const status = useProperty("vpnInstallState");

  const fromDaemonNotActive =
    (location.state as { fromDaemonNotActive?: boolean })?.fromDaemonNotActive ?? false;
  const isCompleted = status?.phase === VpnInstallPhase.COMPLETED;
  const showGoBack = !fromDaemonNotActive || isCompleted;

  const isRunning =
    status?.phase === VpnInstallPhase.DOWNLOADING ||
    status?.phase === VpnInstallPhase.EXTRACTING ||
    status?.phase === VpnInstallPhase.INSTALLING;
  const statusLabel = describeStatus(status);
  const downloadProgress = status?.phase === VpnInstallPhase.DOWNLOADING ? status.download : null;

  const handleStartInstall = async () => {
    setIsStarting(true);
    const trimmedUrl = customUrl.trim();
    const outcome = await request({
      case: "startTailscaleInstall",
      value: {
        source:
          downloadSource === "custom"
            ? { case: "customUrl", value: trimmedUrl }
            : {
                case: "latest",
                value:
                  downloadSource === "accelerated"
                    ? TailscaleDownloadSource.LEAFKVM_CDN
                    : TailscaleDownloadSource.OFFICIAL,
              },
      },
    });
    setIsStarting(false);
    if (!outcome.ok) return;
    notifications.success(t("SettingsVpn.InstallStarted"));
  };

  const handleCancelInstall = async () => {
    setIsCancelling(true);
    const outcome = await request({ case: "cancelVpnInstall", value: {} });
    setIsCancelling(false);
    if (!outcome.ok) return;
    notifications.success(t("SettingsVpn.InstallCancelled"));
  };

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsVpn.InstallTailscale")}
        description={t("SettingsVpn.InstallDescription")}
      />
      <Fieldset className="space-y-4">
        <div className="flex flex-wrap gap-2">
          {showGoBack && (
            <Button
              size="SM"
              theme={isCompleted ? "primary" : "light"}
              text={t("SettingsVpn.GoBack")}
              LeadingIcon={LuArrowLeft}
              onClick={() => navigateTo("/settings/vpn")}
              disabled={isStarting || isRunning}
            />
          )}
          {!isRunning ? (
            <Button
              size="SM"
              theme={isCompleted ? "light" : "primary"}
              text={t("SettingsVpn.InstallOrUpdate")}
              loading={isStarting}
              disabled={isCancelling || status === undefined}
              onClick={() => handleStartInstall()}
            />
          ) : (
            <Button
              size="SM"
              theme="danger"
              text={t("SettingsVpn.Cancel")}
              loading={isCancelling}
              onClick={() => handleCancelInstall()}
            />
          )}
        </div>

        <SettingsItem
          title={t("SettingsVpn.DownloadSource")}
          description={t("SettingsVpn.DownloadSourceDescription")}
        >
          <SearchableSelect
            label={
              downloadSource === "custom"
                ? customUrl
                : sourceOptions.find(option => option.id === downloadSource)?.label
            }
            ariaLabel={t("SettingsVpn.DownloadSource")}
            searchPlaceholder={t("SettingsVpn.CustomUrlPlaceholder")}
            searchInputType="url"
            initialQuery={downloadSource === "custom" ? customUrl : ""}
            contentClassName="w-96"
            disabled={isStarting || isRunning}
            pinned={{
              options: sourceOptions.map(option => ({
                ...option,
                selected: option.id === downloadSource,
                onSelect: () => setSourceChoice(option.id),
              })),
            }}
            search={query => {
              const url = query.trim();
              try {
                const parsed = new URL(url);
                if (parsed.protocol !== "https:" && parsed.protocol !== "http:") return [];
              } catch {
                return [];
              }
              return [
                {
                  id: "custom",
                  label: t("SettingsVpn.UseCustomUrl"),
                  lines: [
                    <span key="url" className="break-all">
                      {url}
                    </span>,
                  ],
                  selected: downloadSource === "custom" && customUrl === url,
                  onSelect: () => {
                    setCustomUrl(url);
                    setSourceChoice("custom");
                  },
                },
              ];
            }}
            emptyText={t("SettingsVpn.CustomUrlHint")}
          />
        </SettingsItem>

        <div className="space-y-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-slate-700 dark:text-slate-200">
            <span>
              {t("SettingsVpn.Status")}: {statusLabel}
            </span>
            {isRunning && <LoadingSpinner className={cx("ml-1 inline h-4 w-4 align-baseline")} />}
          </div>

          {downloadProgress ? (
            <div className="space-y-1 rounded-md bg-slate-900/5 p-3 text-sm text-slate-900 dark:bg-slate-50/5 dark:text-slate-50">
              <div className="mb-1 text-xs text-slate-600 dark:text-slate-300">
                {t("SettingsVpn.Downloading")}
              </div>
              <TransferProgress progress={downloadProgress} />
            </div>
          ) : null}

          {status?.phase === VpnInstallPhase.FAILED && status.error ? (
            <div className="text-sm text-red-600 dark:text-red-400">{status.error}</div>
          ) : null}
        </div>
      </Fieldset>
    </div>
  );
}
