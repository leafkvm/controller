import { ReactNode, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuArrowLeft, LuArrowRight, LuCheck, LuEthernetPort, LuWifi, LuX } from "react-icons/lu";
import { TbBuildingBridge2, TbCircleCheckFilled, TbClockFilled } from "react-icons/tb";

import { LinkButton } from "@components/Button";
import Card, { GridCard } from "@components/Card";
import { SettingsPageHeader } from "@/components/SettingsPageheader";
import { Ipv4Mode, NetworkSharingMode, type NetworkConfig } from "@/api/gen/network_pb";
import { WlanMode } from "@/api/gen/wlan_pb";
import { setProperty, useProperty } from "@/hooks/useProperty";
import notifications from "@/notifications";
import { cx } from "@/tv";

type SelectableSharingMode =
  | NetworkSharingMode.ETH_TO_WIFI_ROUTER
  | NetworkSharingMode.WIFI_TO_ETH
  | NetworkSharingMode.ETH_TO_WIFI_BRIDGE;

interface RequirementItem {
  key: string;
  met: boolean;
  label: string;
  recommended?: boolean;
  linkTo?: string;
  linkLabel?: string;
}

interface ModeDefinition {
  value: SelectableSharingMode;
  titleKey: string;
  descriptionKey: string;
  requirementBuilder: (state: {
    wlanMode: WlanMode | undefined;
    networkConfig: NetworkConfig | undefined;
  }) => RequirementItem[];
  renderIllustration: (status: ReactNode) => ReactNode;
}

// A plain dot-and-stem "i": the icon sets only offer it in a ring or with serifs.
function PlainInfoIcon({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 24 24" className={className} aria-hidden="true">
      <circle cx="12" cy="5.5" r="2" fill="currentColor" />
      <path d="M12 11v9" stroke="currentColor" strokeWidth="3.5" strokeLinecap="round" />
    </svg>
  );
}

function EndpointNode({
  icon,
  label,
  preserveLabelSpace = true,
}: {
  icon: ReactNode;
  label?: string;
  preserveLabelSpace?: boolean;
}) {
  return (
    <div className="flex flex-col items-center gap-y-2">
      <div className="rounded-full bg-blue-100 p-3 dark:bg-blue-950/60">{icon}</div>
      {(label || preserveLabelSpace) && (
        <span
          className={cx(
            "text-[0.6875rem] font-semibold tracking-[0.18em] uppercase",
            label ? "text-slate-500 dark:text-slate-400" : "invisible",
          )}
        >
          {label ?? "label"}
        </span>
      )}
    </div>
  );
}

function ModeCardIllustration({
  left,
  center,
  right,
  status,
}: {
  left: ReactNode;
  center: ReactNode;
  right: ReactNode;
  status?: ReactNode;
}) {
  return (
    <div className="flex items-center justify-center gap-x-3 text-blue-700 dark:text-blue-300">
      {left}
      <div className="relative text-slate-400 dark:text-slate-500">
        {center}
        {/* Hangs below the connector without shifting it, so the three
            cards' diagrams stay aligned whether or not one has a status. */}
        {status && <div className="absolute top-full left-1/2 mt-1 -translate-x-1/2">{status}</div>}
      </div>
      {right}
    </div>
  );
}

export default function SettingsNetworkSharingRoute() {
  const { t } = useTranslation();

  // The old single `getSharingMode` result splits across two properties:
  // the configured mode lives on `network_config`, the realized one is its
  // own read-only property, and `matches` is now computed here.
  const networkConfig = useProperty("networkConfig");
  const configuredMode = networkConfig?.sharingMode ?? NetworkSharingMode.NONE;
  const effectiveMode = useProperty("effectiveSharingMode")?.mode ?? NetworkSharingMode.NONE;
  const matches = configuredMode === effectiveMode;
  const wlanMode = useProperty("wlanConfig")?.mode;

  const [savingMode, setSavingMode] = useState<NetworkSharingMode | null>(null);
  // Which card is expanded. It starts on the enabled mode (the first card if
  // none) once the config has loaded, then only changes when the user clicks a
  // card, so switching a mode on or off never moves it.
  const defaultMode: SelectableSharingMode =
    configuredMode === NetworkSharingMode.NONE
      ? NetworkSharingMode.ETH_TO_WIFI_ROUTER
      : configuredMode;
  const [pickedMode, setPickedMode] = useState<SelectableSharingMode | null>(null);
  if (pickedMode === null && networkConfig !== undefined) {
    setPickedMode(defaultMode);
  }
  const selectedMode = pickedMode ?? defaultMode;

  const modeDefinitions = useMemo<ModeDefinition[]>(
    () => [
      {
        value: NetworkSharingMode.ETH_TO_WIFI_ROUTER,
        titleKey: "SettingsNetworkSharing.Modes.Router.Title",
        descriptionKey: "SettingsNetworkSharing.Modes.Router.Description",
        requirementBuilder: state => [
          {
            key: "wlan-ap",
            met: state.wlanMode === WlanMode.AP,
            label: t("SettingsNetworkSharing.Requirements.WlanAp"),
            linkTo: "../wlan",
            linkLabel: t("SettingsNetworkSharing.Actions.ConfigureWlan"),
          },
          {
            key: "ethernet-enabled",
            met: state.networkConfig?.ipv4Mode !== Ipv4Mode.DISABLED,
            label: t("SettingsNetworkSharing.Requirements.EthernetEnabled"),
            linkTo: "../network",
            linkLabel: t("SettingsNetworkSharing.Actions.ConfigureEthernet"),
          },
        ],
        renderIllustration: status => (
          <ModeCardIllustration
            status={status}
            left={
              <EndpointNode
                icon={<LuEthernetPort className="h-7 w-7" />}
                label={t("SettingsNetworkSharing.Diagram.Wan")}
              />
            }
            center={<LuArrowRight className="h-6 w-6" />}
            right={
              <EndpointNode
                icon={<LuWifi className="h-7 w-7" />}
                label={t("SettingsNetworkSharing.Diagram.Lan")}
              />
            }
          />
        ),
      },
      {
        value: NetworkSharingMode.WIFI_TO_ETH,
        titleKey: "SettingsNetworkSharing.Modes.Receiver.Title",
        descriptionKey: "SettingsNetworkSharing.Modes.Receiver.Description",
        requirementBuilder: state => [
          {
            key: "wlan-station",
            met: state.wlanMode === WlanMode.STATION,
            label: t("SettingsNetworkSharing.Requirements.WlanStation"),
            linkTo: "../wlan",
            linkLabel: t("SettingsNetworkSharing.Actions.ConfigureWlan"),
          },
          {
            key: "ethernet-enabled",
            met: state.networkConfig?.ipv4Mode !== Ipv4Mode.DISABLED,
            label: t("SettingsNetworkSharing.Requirements.EthernetEnabled"),
            linkTo: "../network",
            linkLabel: t("SettingsNetworkSharing.Actions.ConfigureEthernet"),
          },
          {
            key: "ethernet-static",
            met: state.networkConfig?.ipv4Mode === Ipv4Mode.STATIC,
            label: t("SettingsNetworkSharing.Requirements.EthernetStatic"),
            linkTo: "../network",
            linkLabel: t("SettingsNetworkSharing.Actions.ConfigureEthernet"),
          },
          {
            key: "dhcp-server",
            met:
              state.networkConfig?.ipv4Mode === Ipv4Mode.STATIC &&
              Boolean(state.networkConfig.ipv4Static?.dhcpServer),
            label: t("SettingsNetworkSharing.Requirements.DhcpRecommended"),
            recommended: true,
            linkTo: "../network",
            linkLabel: t("SettingsNetworkSharing.Actions.ConfigureEthernet"),
          },
        ],
        renderIllustration: status => (
          <ModeCardIllustration
            status={status}
            left={
              <EndpointNode
                icon={<LuEthernetPort className="h-7 w-7" />}
                label={t("SettingsNetworkSharing.Diagram.Lan")}
              />
            }
            center={<LuArrowLeft className="h-6 w-6" />}
            right={
              <EndpointNode
                icon={<LuWifi className="h-7 w-7" />}
                label={t("SettingsNetworkSharing.Diagram.Wan")}
              />
            }
          />
        ),
      },
      {
        value: NetworkSharingMode.ETH_TO_WIFI_BRIDGE,
        titleKey: "SettingsNetworkSharing.Modes.Bridge.Title",
        descriptionKey: "SettingsNetworkSharing.Modes.Bridge.Description",
        requirementBuilder: state => [
          {
            key: "wlan-ap",
            met: state.wlanMode === WlanMode.AP,
            label: t("SettingsNetworkSharing.Requirements.WlanAp"),
            linkTo: "../wlan",
            linkLabel: t("SettingsNetworkSharing.Actions.ConfigureWlan"),
          },
          {
            key: "ethernet-enabled",
            met: state.networkConfig?.ipv4Mode !== Ipv4Mode.DISABLED,
            label: t("SettingsNetworkSharing.Requirements.EthernetEnabled"),
            linkTo: "../network",
            linkLabel: t("SettingsNetworkSharing.Actions.ConfigureEthernet"),
          },
        ],
        renderIllustration: status => (
          <ModeCardIllustration
            status={status}
            left={
              <EndpointNode
                icon={<LuEthernetPort className="h-7 w-7" />}
                preserveLabelSpace={false}
              />
            }
            center={<TbBuildingBridge2 className="h-6 w-6" />}
            right={
              <EndpointNode icon={<LuWifi className="h-7 w-7" />} preserveLabelSpace={false} />
            }
          />
        ),
      },
    ],
    [t],
  );

  const currentModeDefinition =
    modeDefinitions.find(mode => mode.value === selectedMode) ?? modeDefinitions[0];
  const requirements = currentModeDefinition.requirementBuilder({
    wlanMode,
    networkConfig,
  });
  const isSelectedModeConfigured = configuredMode === selectedMode;
  // `selectedMode` is never NONE, so "the selected mode is the configured
  // one" already implies sharing is switched on.
  const showingIneffectiveState = isSelectedModeConfigured && !matches;

  const handleSetSharingMode = async (mode: NetworkSharingMode) => {
    setSavingMode(mode);
    // Single-field write into the shared `network_config` message, so it
    // has to go through setProperty's read-modify-write. Confirmation that
    // it took is the `effective_sharing_mode` push, not this response —
    // and the stack restart may drop this very connection first.
    const outcome = await setProperty("networkConfig", { sharingMode: mode });
    setSavingMode(null);
    if (!outcome.ok) return;

    notifications.success(t("SettingsNetwork.Saved"));
    if (mode === NetworkSharingMode.ETH_TO_WIFI_ROUTER) {
      notifications.success(t("SettingsNetworkSharing.RouterReconnectNotice"));
    }
  };

  return (
    <div className="space-y-6">
      <SettingsPageHeader
        title={t("SettingsNetworkSharing.Title")}
        description={t("SettingsNetworkSharing.Description")}
      />

      <div className="grid gap-4 md:grid-cols-3">
        {modeDefinitions.map(mode => {
          const selected = selectedMode === mode.value;
          const configured = configuredMode === mode.value;
          const effective = effectiveMode === mode.value && matches;

          return (
            <GridCard
              key={mode.value}
              cardClassName={cx(
                "h-full transition-all duration-200",
                selected
                  ? "outline-2 outline-blue-700 dark:outline-blue-400"
                  : "outline-1 outline-slate-800/20 dark:outline-slate-300/10",
              )}
            >
              <div
                className="cursor-pointer space-y-4 p-4"
                onClick={() => setPickedMode(mode.value)}
              >
                <div className="flex min-h-23 items-center justify-center">
                  {mode.renderIllustration(
                    configured &&
                      (effective ? (
                        <TbCircleCheckFilled
                          className="h-4 w-4 text-green-600 dark:text-green-400"
                          aria-label={t("SettingsNetworkSharing.Active")}
                        />
                      ) : (
                        <TbClockFilled
                          className="h-4 w-4 text-amber-500 dark:text-amber-400"
                          aria-label={t("SettingsNetworkSharing.Pending")}
                        />
                      )),
                  )}
                </div>
                <div className="space-y-1">
                  <h3 className="text-base font-bold text-slate-950 dark:text-white">
                    {t(mode.titleKey)}
                  </h3>
                  <p className="text-sm leading-relaxed text-slate-600 dark:text-slate-300">
                    {t(mode.descriptionKey)}
                  </p>
                </div>
              </div>
            </GridCard>
          );
        })}
      </div>

      <Card className="overflow-hidden">
        <div className="space-y-5 p-5">
          <div className="flex flex-wrap items-start justify-between gap-4">
            <div className="space-y-1">
              <h3 className="text-lg font-bold text-slate-950 dark:text-white">
                {t(currentModeDefinition.titleKey)}
              </h3>
              <p className="text-sm text-slate-600 dark:text-slate-300">
                {t(currentModeDefinition.descriptionKey)}
              </p>
            </div>
            <button
              type="button"
              className="cursor-pointer"
              onClick={() => {
                void handleSetSharingMode(
                  isSelectedModeConfigured ? NetworkSharingMode.NONE : selectedMode,
                );
              }}
              disabled={savingMode !== null || networkConfig === undefined}
              aria-label={t("SettingsNetworkSharing.Actions.ToggleMode")}
            >
              <span
                className={cx(
                  "flex h-8 w-14 items-center rounded-full p-1 transition-colors",
                  isSelectedModeConfigured
                    ? "bg-blue-700 dark:bg-blue-500"
                    : "bg-slate-300 dark:bg-slate-700",
                  savingMode !== null ? "opacity-60" : "",
                )}
              >
                <span
                  className={cx(
                    "h-6 w-6 rounded-full bg-white shadow-sm transition-transform",
                    isSelectedModeConfigured ? "translate-x-6" : "translate-x-0",
                  )}
                />
              </span>
            </button>
          </div>

          {showingIneffectiveState && (
            <div className="rounded-sm border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800 dark:border-amber-900/60 dark:bg-amber-950/20 dark:text-amber-200">
              {t("SettingsNetworkSharing.IneffectiveDescription")}
            </div>
          )}

          <div className="space-y-3">
            <h4 className="text-sm font-semibold text-slate-800 dark:text-slate-200">
              {t("SettingsNetworkSharing.RequirementsTitle")}
            </h4>
            <div className="space-y-2">
              {requirements.map(item => (
                <div
                  key={item.key}
                  className={cx(
                    "flex flex-wrap items-center justify-between gap-3 rounded-sm border px-3 py-3",
                    item.met
                      ? "border-green-200 bg-green-50/70 dark:border-green-900/60 dark:bg-green-950/20"
                      : item.recommended
                        ? "border-blue-200 bg-blue-50/70 dark:border-blue-900/60 dark:bg-blue-950/20"
                        : "border-yellow-200 bg-yellow-50/70 dark:border-yellow-900/60 dark:bg-yellow-950/20",
                  )}
                >
                  <div className="flex items-start gap-x-3">
                    <div
                      className={cx(
                        "mt-0.5 rounded-full p-1",
                        item.met
                          ? "bg-green-600 text-white"
                          : item.recommended
                            ? "bg-blue-600 text-white"
                            : "bg-yellow-500 text-white",
                      )}
                    >
                      {item.met ? (
                        <LuCheck className="h-3.5 w-3.5" />
                      ) : item.recommended ? (
                        <PlainInfoIcon className="h-3.5 w-3.5" />
                      ) : (
                        <LuX className="h-3.5 w-3.5" />
                      )}
                    </div>
                    <div className="space-y-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-sm font-medium text-slate-900 dark:text-white">
                          {item.label}
                        </span>
                        {item.recommended ? (
                          <span className="rounded-full bg-blue-100 px-2 py-0.5 text-[0.6875rem] font-medium text-blue-700 dark:bg-blue-900/50 dark:text-blue-300">
                            {t("SettingsNetworkSharing.Recommended")}
                          </span>
                        ) : (
                          <span
                            className={cx(
                              "rounded-full px-2 py-0.5 text-[0.6875rem] font-medium",
                              item.met
                                ? "bg-green-100 text-green-700 dark:bg-green-900/50 dark:text-green-300"
                                : "bg-yellow-100 text-yellow-700 dark:bg-yellow-900/50 dark:text-yellow-300",
                            )}
                          >
                            {t("SettingsNetworkSharing.Required")}
                          </span>
                        )}
                      </div>
                      <span className="text-xs text-slate-500 dark:text-slate-400">
                        {item.met
                          ? t("SettingsNetworkSharing.RequirementReady")
                          : t("SettingsNetworkSharing.RequirementPending")}
                      </span>
                    </div>
                  </div>
                  {!item.met && item.linkTo && item.linkLabel && (
                    <LinkButton to={item.linkTo} size="XS" theme="light" text={item.linkLabel} />
                  )}
                </div>
              ))}
            </div>
          </div>
        </div>
      </Card>
    </div>
  );
}
