import { JSX, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { CheckCircleIcon, ExclamationTriangleIcon, XCircleIcon } from "@heroicons/react/20/solid";

import { GridCard } from "@components/Card";
import { Checkbox } from "@components/Checkbox";
import { setProperty, useLazyProperty, useProperty } from "@/hooks/useProperty";
import { request, requestValue } from "@/hooks/useKvmClient";
import { useTailscaleCommandStore } from "@/hooks/stores";
import LoadingSpinner from "@components/LoadingSpinner";
import { Button } from "@components/Button";
import Modal, { ModalCloseButton } from "@components/Modal";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import CopyButton from "@components/CopyButton";
import { TailscaleLoginDialog } from "@components/TailscaleLoginDialog";
import { ErrorCode } from "@/api/gen/common_pb";

import { SettingsItem } from "./devices.$id.settings";

// Types for Tailscale status response
interface TailscaleUser {
  ID: number;
  LoginName: string;
}

interface TailscaleSelf {
  UserID: number;
  KeyExpiry?: string;
  HostName: string;
}

interface TailscaleStatus {
  Version: string;
  BackendState:
    "Running" | "Stopped" | "NeedsLogin" | "NeedsMachineAuth" | "Starting" | "NoState" | string;
  TailscaleIPs: string[] | null;
  Health: string[] | null;
  Self: TailscaleSelf;
  User: Record<string, TailscaleUser> | null;
}

// The localapi prefs the page offers as checkboxes, each one `tailscale
// set` flag.
interface TailscalePrefs {
  RouteAll: boolean; // --accept-routes
  CorpDNS: boolean; // --accept-dns
}

const PREF_FLAGS = [
  { pref: "RouteAll", flag: "--accept-routes", key: "AcceptRoutes" },
  { pref: "CorpDNS", flag: "--accept-dns", key: "AcceptDns" },
] as const;

// Stub function for formatting time duration - can be enhanced later
function formatKeyExpiry(expiryDate: string): string {
  const expiry = new Date(expiryDate);
  const now = new Date();
  const diffMs = expiry.getTime() - now.getTime();

  if (diffMs < 0) {
    return "Expired";
  }

  const diffDays = Math.floor(diffMs / (1000 * 60 * 60 * 24));

  if (diffDays > 365) {
    const years = Math.floor(diffDays / 365);
    return `in ${years} year${years > 1 ? "s" : ""}`;
  } else if (diffDays > 30) {
    const months = Math.floor(diffDays / 30);
    return `in ${months} month${months > 1 ? "s" : ""}`;
  } else if (diffDays > 0) {
    return `in ${diffDays} day${diffDays > 1 ? "s" : ""}`;
  } else {
    const diffHours = Math.floor(diffMs / (1000 * 60 * 60));
    if (diffHours > 0) {
      return `in ${diffHours} hour${diffHours > 1 ? "s" : ""}`;
    }
    const diffMinutes = Math.floor(diffMs / (1000 * 60));
    return `in ${diffMinutes} minute${diffMinutes > 1 ? "s" : ""}`;
  }
}

interface TailscaleCommandDialogProps {
  open: boolean;
  onClose: () => void;
  onStop: () => void;
}

const httpLinkRegex = /^https?:\/\/[^\s]+$/i;

function linkifyOutput(text: string): (string | JSX.Element)[] {
  const splitRegex = /(https?:\/\/[^\s]+)/gi;

  return text.split(splitRegex).map((segment, index) => {
    if (httpLinkRegex.test(segment)) {
      return (
        <a
          key={`link-${index}`}
          href={segment}
          target="_blank"
          rel="noreferrer noopener"
          className="text-blue-300 underline"
        >
          {segment}
        </a>
      );
    }

    return <span key={`text-${index}`}>{segment}</span>;
  });
}

function TailscaleCommandDialog({ open, onClose, onStop }: TailscaleCommandDialogProps) {
  const { t } = useTranslation();
  // output is a string
  const { isRunning, output, exitCode, pid } = useTailscaleCommandStore();
  const outputRef = useRef<HTMLDivElement>(null);

  const handleStop = useCallback(() => {
    if (!isRunning || pid === null || exitCode !== null) return;
    onStop();
  }, [exitCode, isRunning, onStop, pid]);

  // Auto-scroll output to bottom when new content arrives
  useEffect(() => {
    if (outputRef.current) {
      outputRef.current.scrollTop = outputRef.current.scrollHeight;
    }
  }, [output]);

  // Auto-close dialog if process exited without any meaningful output
  useEffect(() => {
    if (!open) return;

    if (exitCode !== null && output.trim().length === 0) {
      onClose();
    }
  }, [exitCode, onClose, open, output]);

  return (
    <Modal open={open} onClose={onClose}>
      <div className="mx-auto max-w-xl px-4 transition-all duration-300 ease-in-out">
        <div className="pointer-events-auto relative w-full overflow-hidden rounded-lg bg-white p-6 text-left shadow-xl transition-all dark:bg-slate-800">
          <ModalCloseButton onClick={onClose} />
          <div className="space-y-4">
            <div className="flex items-center justify-between pr-8">
              <h2 className="text-lg font-bold text-black dark:text-white">
                {t("SettingsVpn.Command.Title")}
              </h2>
              {isRunning && (
                <div className="flex items-center gap-2">
                  <LoadingSpinner className="h-4 w-4" />
                  <span className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsVpn.Command.Running")}
                  </span>
                </div>
              )}
              {exitCode !== null && (
                <div className="flex items-center gap-2">
                  {exitCode === 0 ? (
                    <>
                      <CheckCircleIcon className="h-5 w-5 text-green-600 dark:text-green-400" />
                      <span className="text-sm text-green-600 dark:text-green-400">
                        {t("SettingsVpn.Command.Success")}
                      </span>
                    </>
                  ) : (
                    <>
                      <XCircleIcon className="h-5 w-5 text-red-600 dark:text-red-400" />
                      <span className="text-sm text-red-600 dark:text-red-400">
                        {t("SettingsVpn.Command.ExitCode", { code: exitCode })}
                      </span>
                    </>
                  )}
                </div>
              )}
            </div>

            {/* Output box */}
            <div
              ref={outputRef}
              className="h-64 overflow-auto rounded-md border border-slate-200 bg-slate-900 p-3 font-mono text-xs text-slate-100 dark:border-slate-700"
            >
              <pre className="break-words whitespace-pre-wrap">{linkifyOutput(output || "")}</pre>
            </div>

            <div className="flex justify-end">
              <Button
                size="SM"
                theme="danger"
                text={t("SettingsVpn.Command.Stop")}
                onClick={handleStop}
                disabled={!isRunning || pid === null}
              />
            </div>
          </div>
        </div>
      </div>
    </Modal>
  );
}

export default function TailscaleSettings() {
  const { t } = useTranslation();
  // Pushed on connect and whenever the marker file moves, by anyone.
  const tailscaleEnabled = useProperty("tailscaleEnabled");
  const { navigateTo } = useDeviceUiNavigation();

  // `undefined` = the burst has not landed; treat that as enabled so the
  // page does not flash the disabled card on every load.
  const isDisabled = tailscaleEnabled?.enabled === false;

  // `tailscale_status` is [lazy]: never pushed unasked, so this keeps the
  // old 1 s cadence — as `request_property`, not as an RPC poll. Switched
  // off, the answer cannot change on its own, so one read is enough and
  // the device is spared a D-Bus round trip per second.
  const tailscaleStatus = useLazyProperty("tailscaleStatus", isDisabled ? undefined : 1000);

  // Tailscale command state from store
  const {
    exitCode: commandExitCode,
    startCommand,
    reset: resetCommand,
    pid: commandPid,
  } = useTailscaleCommandStore();

  const [commandDialogOpen, setCommandDialogOpen] = useState(false);
  const [loginDialogOpen, setLoginDialogOpen] = useState(false);
  const [enabling, setEnabling] = useState(false);

  const navigateToVpnInstaller = useCallback(
    (fromDaemonNotActive = false) => {
      navigateTo("/settings/vpn/install-tailscale", { state: { fromDaemonNotActive } });
    },
    [navigateTo],
  );

  // The daemon's status body is still raw localapi JSON, parsed here.
  // The old `"TailscaleDaemonNotActive"` sentinel result is
  // `daemon_active == false`.
  const parsed = useMemo<{
    status: TailscaleStatus | null;
    prefs?: TailscalePrefs;
    error: string | null;
  }>(() => {
    // Switched off, there is no daemon to describe. Said here rather than
    // per-block so nothing downstream can render a stale "Running" from
    // the read that raced the service actually stopping.
    if (isDisabled) return { status: null, error: null };
    if (!tailscaleStatus) return { status: null, error: null };
    if (!tailscaleStatus.daemonActive) return { status: null, error: null };
    // Unit up but its local API did not answer (still starting, or
    // wedged) — the server reports that as an active daemon with no
    // body rather than as an inactive one, so that a hiccup does not
    // bounce the user to the installer.
    if (!tailscaleStatus.statusJson) {
      return { status: null, error: t("SettingsVpn.DaemonNotAnswering") };
    }
    try {
      return {
        status: JSON.parse(tailscaleStatus.statusJson) as TailscaleStatus,
        // An empty body (unreadable prefs) just hides the options.
        prefs: tailscaleStatus.prefsJson
          ? (JSON.parse(tailscaleStatus.prefsJson) as TailscalePrefs)
          : undefined,
        error: null,
      };
    } catch (e) {
      return { status: null, error: e instanceof Error ? e.message : String(e) };
    }
  }, [isDisabled, tailscaleStatus, t]);

  const { status, prefs, error } = parsed;
  const loading = tailscaleStatus === undefined;

  // An inactive daemon normally means Tailscale is not installed, so the
  // page hands the user to the installer. Not when the service was
  // switched off — then the daemon is meant to be down, and the card
  // below is the way back.
  const isDaemonInactive =
    !isDisabled &&
    tailscaleStatus !== undefined &&
    tailscaleStatus.installed &&
    !tailscaleStatus.daemonActive;

  useEffect(() => {
    if (isDisabled) return;
    if (tailscaleStatus && !tailscaleStatus.installed) navigateToVpnInstaller(true);
  }, [isDisabled, tailscaleStatus, navigateToVpnInstaller]);

  const handleEnableService = useCallback(() => {
    setEnabling(true);
    void (async () => {
      // No optimistic echo: the marker file is watched, so the new value
      // arrives as a `tailscale_enabled` push either way.
      await setProperty("tailscaleEnabled", { enabled: true });
      setEnabling(false);
    })();
  }, []);

  // Function to run a tailscale command
  const runTailscaleCommand = useCallback(
    (args: string[]) => {
      resetCommand();
      setCommandDialogOpen(true);

      void (async () => {
        const outcome = await requestValue(
          { case: "runTailscaleCommand", value: { args } },
          "runTailscaleCommand",
        );
        if (!outcome.ok) return;
        // Output and exit arrive as Event.tailscale_command_event, fanned
        // out into this store by `devices.$id.tsx`.
        startCommand(outcome.value.pid);
      })();
    },
    [resetCommand, startCommand],
  );

  const terminateCommand = useCallback(() => {
    if (commandPid === null || commandExitCode !== null) return;
    void (async () => {
      await request({ case: "terminateTailscaleCommand", value: { pid: commandPid } });
    })();
  }, [commandExitCode, commandPid]);

  const handleCloseCommandDialog = useCallback(() => {
    if (commandExitCode === null) {
      terminateCommand();
    }
    setCommandDialogOpen(false);
    // No explicit refresh: the lazy poll re-reads within a second.
  }, [commandExitCode, terminateCommand]);

  // Get current user's login name from the User map
  const getCurrentUserLoginName = (): string | null => {
    if (!status?.User || !status?.Self?.UserID) return null;
    const userId = status.Self.UserID;
    const user = Object.values(status.User).find(u => u.ID === userId);
    return user?.LoginName || null;
  };

  const loginName = getCurrentUserLoginName();
  const isLoggedIn = status?.Self?.UserID ? true : false;
  // The alternative server in use, as the device reports it; "" = official.
  const loginServer = tailscaleStatus?.loginServer ?? "";

  const login = useCallback(
    async (server: string | undefined) => {
      resetCommand();
      const outcome = await requestValue(
        { case: "tailscaleLogin", value: { loginServer: server } },
        "tailscaleLogin",
        { handles: [ErrorCode.INVALID_ARGUMENT] },
      );
      if (!outcome.ok) return outcome.code === ErrorCode.INVALID_ARGUMENT ? "invalid" : "failed";
      setCommandDialogOpen(true);
      startCommand(outcome.value.pid);
      return null;
    },
    [resetCommand, startCommand],
  );

  const handleUp = useCallback(() => {
    runTailscaleCommand(["up"]);
  }, [runTailscaleCommand]);

  const handleDown = useCallback(() => {
    runTailscaleCommand(["down"]);
  }, [runTailscaleCommand]);

  const handleReinstallOrUpdate = useCallback(() => {
    navigateToVpnInstaller();
  }, [navigateToVpnInstaller]);

  const handleLogout = useCallback(() => {
    const confirmed = window.confirm(t("SettingsVpn.LogoutConfirm"));
    if (!confirmed) return;

    runTailscaleCommand(["logout"]);
  }, [runTailscaleCommand, t]);

  let statusVariant: undefined | "warning" | "danger" | "success" | "info" = undefined;
  if (status?.BackendState === "NeedsLogin" || status?.BackendState === "Stopped") {
    statusVariant = "warning";
  } else if (status?.BackendState === "Running") {
    statusVariant = "success";
  }

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <h1 className="text-lg font-semibold dark:text-white">{t("SettingsVpn.Tailscale")}</h1>
        {/* These all act on a running daemon, so they are keyed off
            `status`, which is null whenever it is not running — including
            while Tailscale is switched off. */}
        <div className="flex items-center gap-2">
          {status?.BackendState === "NeedsLogin" && (
            <Button
              size="SM"
              theme="primary"
              text={t("SettingsVpn.Login")}
              onClick={() => setLoginDialogOpen(true)}
            />
          )}
          {status?.BackendState === "Stopped" && (
            <Button size="SM" theme="primary" text={t("SettingsVpn.Up")} onClick={handleUp} />
          )}
          {status?.BackendState === "Running" && (
            <Button size="SM" theme="light" text={t("SettingsVpn.Down")} onClick={handleDown} />
          )}
          {(status?.BackendState === "Running" || status?.BackendState === "Stopped") && (
            <Button size="SM" theme="light" text={t("SettingsVpn.Logout")} onClick={handleLogout} />
          )}
          <Button
            size="SM"
            theme="light"
            text={t("SettingsVpn.ReinstallOrUpdate")}
            onClick={handleReinstallOrUpdate}
          />
        </div>
      </div>

      {/* Only ever surfaced while off, and then as one thing to fix.
          A device with the service running says nothing about it, so
          "enable service" cannot be mistaken for `tailscale up`. */}
      {isDisabled && (
        <GridCard>
          <div className="flex flex-col gap-4 p-6">
            <div>
              <h3 className="text-sm font-medium text-black dark:text-white">
                {t("SettingsVpn.ServiceDisabledTitle")}
              </h3>
              <p className="mt-1 text-sm text-slate-600 dark:text-slate-400">
                {t("SettingsVpn.ServiceDisabledDescription")}
              </p>
            </div>
            <div>
              <Button
                size="SM"
                theme="primary"
                text={t("SettingsVpn.EnableService")}
                loading={enabling}
                onClick={handleEnableService}
              />
            </div>
          </div>
        </GridCard>
      )}

      {isDaemonInactive && (
        <GridCard>
          <div className="flex flex-col gap-4 p-6">
            <div>
              <h3 className="text-sm font-medium text-black dark:text-white">
                {t("SettingsVpn.DaemonInactiveTitle")}
              </h3>
              <p className="mt-1 text-sm text-slate-600 dark:text-slate-400">
                {t("SettingsVpn.DaemonInactiveDescription")}
              </p>
            </div>
            <div>
              <Button
                size="SM"
                theme="primary"
                text={t("SettingsVpn.StartService")}
                loading={enabling}
                onClick={handleEnableService}
              />
            </div>
          </div>
        </GridCard>
      )}

      {!isDisabled && !isDaemonInactive && loading && !status && !error && (
        <GridCard>
          <div className="flex items-center justify-center gap-2 p-8">
            <LoadingSpinner className="h-4 w-4" />
            <span className="text-sm text-slate-600 dark:text-slate-400">
              {t("SettingsVpn.LoadingStatus")}
            </span>
          </div>
        </GridCard>
      )}

      {error && (
        <div className="rounded-md border border-red-200 bg-red-50 p-4 dark:border-red-800 dark:bg-red-900/30">
          <div className="flex items-start gap-3">
            <ExclamationTriangleIcon className="h-5 w-5 text-red-600 dark:text-red-400" />
            <div>
              <h3 className="text-sm font-medium text-red-800 dark:text-red-200">
                {t("SettingsVpn.ErrorFetchingStatus")}
              </h3>
              <p className="mt-2 max-h-32 overflow-auto text-xs text-red-700 dark:text-red-300">
                {error}
              </p>
            </div>
          </div>
        </div>
      )}

      {status && (
        <>
          {/* Status Information */}
          <div className="space-y-4">
            <SettingsItem
              title={t("SettingsVpn.Status")}
              description={status.BackendState}
              variant={statusVariant}
            ></SettingsItem>

            <SettingsItem title={t("SettingsVpn.Version")} description={status.Version} />

            <SettingsItem
              title={t("SettingsVpn.Hostname")}
              description={status.Self?.HostName || t("SettingsVpn.Unknown")}
            />

            {isLoggedIn && loginName && (
              <SettingsItem title={t("SettingsVpn.User")} description={loginName} />
            )}

            {prefs && (
              <SettingsItem
                title={t("SettingsVpn.LoginServer.Title")}
                description={
                  loginServer ? (
                    <span className="break-all">{loginServer}</span>
                  ) : (
                    t("SettingsVpn.LoginServer.Official")
                  )
                }
              />
            )}

            {status.Self?.KeyExpiry && (
              <SettingsItem
                title={t("SettingsVpn.KeyExpiry")}
                description={
                  <span>
                    {formatKeyExpiry(status.Self.KeyExpiry)}
                    <span className="ml-2 text-xs text-slate-500 dark:text-slate-400">
                      ({new Date(status.Self.KeyExpiry).toLocaleDateString()})
                    </span>
                  </span>
                }
              />
            )}

            {status.TailscaleIPs && status.TailscaleIPs.length > 0 && (
              <SettingsItem
                title={t("SettingsVpn.TailscaleIPs")}
                description={
                  <div className="space-y-1">
                    {status.TailscaleIPs.map((ip, index) => (
                      <div key={index} className="font-mono text-sm flex items-center gap-2">
                        {ip} <CopyButton text={ip} />
                      </div>
                    ))}
                  </div>
                }
              />
            )}

            {/* `tailscale set` applies at once; the next poll (1 s) shows
                the new value, and the command dialog closes by itself
                when the command prints nothing. */}
            {prefs &&
              PREF_FLAGS.map(({ pref, flag, key }) => (
                <SettingsItem
                  key={pref}
                  title={t(`SettingsVpn.${key}.Title`)}
                  description={t(`SettingsVpn.${key}.Description`)}
                >
                  <Checkbox
                    checked={prefs[pref]}
                    onChange={e => runTailscaleCommand(["set", `${flag}=${e.target.checked}`])}
                  />
                </SettingsItem>
              ))}

            {/* Health Warnings */}
            {status.Health && status.Health.length > 0 && (
              <div className="rounded-md border border-yellow-200 bg-yellow-50 p-4 dark:border-yellow-700 dark:bg-yellow-900/30">
                <div className="flex items-start gap-3">
                  <ExclamationTriangleIcon className="h-5 w-5 shrink-0 text-yellow-600 dark:text-yellow-400" />
                  <div className="space-y-1">
                    <h3 className="text-sm font-medium text-yellow-800 dark:text-yellow-200">
                      {t("SettingsVpn.HealthWarnings")}
                    </h3>
                    {status.Health.sort((a, b) => a.localeCompare(b)).map((warning, index) => (
                      <div key={index} className="text-sm text-yellow-700 dark:text-yellow-300">
                        {warning}
                      </div>
                    ))}
                  </div>
                </div>
              </div>
            )}
          </div>
        </>
      )}

      <TailscaleLoginDialog
        open={loginDialogOpen}
        currentServer={loginServer}
        onClose={() => setLoginDialogOpen(false)}
        onLogin={login}
      />

      {/* Tailscale Command Dialog */}
      <TailscaleCommandDialog
        open={commandDialogOpen}
        onClose={handleCloseCommandDialog}
        onStop={terminateCommand}
      />
    </div>
  );
}
