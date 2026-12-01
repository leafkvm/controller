import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { create } from "@bufbuild/protobuf";
import dayjs from "dayjs";
import relativeTime from "dayjs/plugin/relativeTime";
import "dayjs/locale/zh-cn";
import { LuEthernetPort } from "react-icons/lu";

import {
  Ipv4Mode,
  Ipv4StaticConfigSchema,
  Ipv6Mode,
  MdnsMode,
  type Ipv4StaticConfig,
  type NetworkConfig,
} from "@/api/gen/network_pb";
import { request } from "@/hooks/useKvmClient";
import { setProperty, useLazyProperty, useProperty } from "@/hooks/useProperty";
import { Button } from "@components/Button";
import { GridCard } from "@components/Card";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { Checkbox } from "@/components/Checkbox";
import InputField, { InputFieldWithLabel } from "@components/InputField";
import { SelectMenuBasic } from "@/components/SelectMenuBasic";
import { SettingsPageHeader } from "@/components/SettingsPageheader";
import Fieldset from "@/components/Fieldset";
import notifications from "@/notifications";

import Ipv6NetworkCard from "../components/Ipv6NetworkCard";
import EmptyCard from "../components/EmptyCard";
import AutoHeight from "../components/AutoHeight";
import DhcpLeaseCard from "../components/DhcpLeaseCard";

import { SettingsItem } from "./devices.$id.settings";
import IPv4StaticForm from "./devices.$id.settings.network.ipv4-static-form";

dayjs.extend(relativeTime);

export function LifeTimeLabel({ date }: { date: Date | null }) {
  const { t, i18n } = useTranslation();
  // The relative label is derived on every render; the timer only forces
  // one every 30 s so "3 minutes ago" keeps up.
  const [, setTick] = useState(0);
  const iso = date?.toISOString() ?? null;

  useEffect(() => {
    if (iso === null) return;
    const interval = setInterval(() => setTick(tick => tick + 1), 1000 * 30);
    return () => clearInterval(interval);
  }, [iso]);

  if (iso === null) {
    return <strong>{t("Common.NotAvailable")}</strong>;
  }

  // The relative time on top, the date below.
  return (
    <>
      <div className="text-sm font-medium">
        {dayjs(iso)
          .locale(i18n.language.startsWith("zh") ? "zh-cn" : "en")
          .fromNow()}
      </div>
      <div className="text-xs text-slate-700 dark:text-slate-300">
        {dayjs(iso).format("YYYY-MM-DD HH:mm")}
      </div>
    </>
  );
}

function sameConfig(a: NetworkConfig, b: NetworkConfig) {
  return JSON.stringify(a) === JSON.stringify(b);
}

export default function SettingsNetworkRoute() {
  const { t } = useTranslation();

  // Both halves are pushed properties. `network_config` is the settable
  // one; `ethernet_state` is read-only and re-pushed whenever the
  // interface's operational state changes, which is what used to require
  // the explicit `getNetworkState` re-read after a save.
  const networkConfig = useProperty("networkConfig");
  const ethernetState = useProperty("ethernetState");
  const uptimeSecs = useLazyProperty("systemTime")?.uptimeSecs;
  const bootReference = uptimeSecs === undefined ? null : Number(uptimeSecs);

  // Unsaved edits, layered over the pushed value rather than seeded from
  // it: `draft` falls back to `network_config` whenever there is nothing
  // pending, so a successful save just clears `edit` and the page renders
  // whatever the server broadcast back. That is the successor to the old
  // `firstNetworkSettings` ref, which had to be re-seeded from the
  // (now nonexistent) response of `setNetworkSettings`.
  const [edit, setEdit] = useState<NetworkConfig | undefined>(undefined);
  const [saving, setSaving] = useState(false);
  const draft = edit ?? networkConfig;

  // Domain is one control ("DHCP provided" / ".local" / custom) over one
  // string field, so both the selected option and the custom text are
  // derived from that field until the user overrides them.
  const [domainOption, setDomainOption] = useState<string | null>(null);
  const [customDomainDraft, setCustomDomainDraft] = useState<string | null>(null);
  const domainValue = draft?.domain ?? "";
  const domainIsPredefined = domainValue === "dhcp" || domainValue === "local";
  const selectedDomainOption =
    domainOption ?? (domainIsPredefined ? domainValue : domainValue === "" ? "dhcp" : "custom");
  const customDomain = customDomainDraft ?? (domainIsPredefined ? "" : domainValue);

  const save = useCallback(
    async (next: NetworkConfig) => {
      setEdit(next);
      setSaving(true);
      // `next` is the whole cached message with this page's edits applied,
      // so setProperty's merge keeps the fields nothing here renders
      // (disable_ethernet, mac_override, sharing_mode). Applying restarts
      // the network stack: this request can fail because the session went
      // away rather than because the settings were rejected.
      const outcome = await setProperty("networkConfig", next);
      setSaving(false);
      if (!outcome.ok) return;
      // Hand the page back to the `property_update` broadcast.
      setEdit(undefined);
      notifications.success(t("SettingsNetwork.Saved"));
    },
    [t],
  );

  const handleRenewLease = useCallback(async () => {
    const outcome = await request({ case: "renewDhcpLease", value: {} });
    if (!outcome.ok) return;
    // The refreshed lease arrives as an `ethernet_state` push.
    notifications.success(t("SettingsNetwork.RenewedLease"));
  }, [t]);

  const handleIpv4ModeChange = (value: string) => {
    if (!draft) return;
    const ipv4Mode = Number(value) as Ipv4Mode;
    if (ipv4Mode === Ipv4Mode.STATIC && !draft.ipv4Static) {
      void save({
        ...draft,
        ipv4Mode,
        ipv4Static: create(Ipv4StaticConfigSchema, {
          address: "192.168.88.100",
          netmask: "255.255.255.0",
          dns: [],
        }),
      });
    } else {
      void save({ ...draft, ipv4Mode });
    }
  };

  const handleIpv4StaticChange = (value: Ipv4StaticConfig) => {
    if (!draft) return;
    void save({ ...draft, ipv4Static: value });
  };

  const handleIpv6ModeChange = (value: string) => {
    if (!draft) return;
    void save({ ...draft, ipv6Mode: Number(value) as Ipv6Mode });
  };

  const handleMdnsChange = (enabled: boolean) => {
    if (!draft) return;
    setEdit({ ...draft, mdnsMode: enabled ? MdnsMode.ENABLED : MdnsMode.DISABLED });
  };

  const handleHostnameChange = (value: string) => {
    if (!draft) return;
    // `hostname` is optional on the wire: blank means "system default".
    setEdit({ ...draft, hostname: value === "" ? undefined : value });
  };

  const handleDomainChange = (value: string) => {
    if (!draft) return;
    setEdit({ ...draft, domain: value });
  };

  const handleDomainOptionChange = (value: string) => {
    setDomainOption(value);
    if (value !== "custom") {
      handleDomainChange(value);
    }
  };

  const handleCustomDomainChange = (value: string) => {
    setCustomDomainDraft(value);
    handleDomainChange(value);
  };

  const [showRenewLeaseConfirm, setShowRenewLeaseConfirm] = useState(false);

  const loaded = draft !== undefined;
  const dirty =
    edit !== undefined && networkConfig !== undefined && !sameConfig(edit, networkConfig);

  return (
    <>
      <Fieldset disabled={!loaded || saving} className="space-y-4">
        <SettingsPageHeader
          title={t("SettingsNetwork.Title")}
          description={t("SettingsNetwork.Description")}
        />
        <div className="space-y-4">
          <SettingsItem
            title={t("SettingsNetwork.MacAddress.Title")}
            description={t("SettingsNetwork.MacAddress.Description")}
          >
            <InputField
              type="text"
              size="SM"
              value={ethernetState?.macAddress ?? ""}
              error={""}
              readOnly={true}
              className="dark:!text-opacity-60"
            />
          </SettingsItem>
        </div>
        <div className="space-y-4">
          <SettingsItem
            title={t("SettingsNetwork.Hostname.Title")}
            description={t("SettingsNetwork.Hostname.Description")}
          >
            <div className="relative">
              <div>
                <InputField
                  size="SM"
                  type="text"
                  placeholder={t("SettingsNetwork.Hostname.Placeholder")}
                  value={draft?.hostname ?? ""}
                  onChange={e => {
                    handleHostnameChange(e.target.value);
                  }}
                />
              </div>
            </div>
          </SettingsItem>
        </div>

        <div className="space-y-4">
          <div className="space-y-1">
            <SettingsItem
              title={t("SettingsNetwork.Domain.Title")}
              description={t("SettingsNetwork.Domain.Description")}
            >
              <div className="space-y-2">
                <SelectMenuBasic
                  size="SM"
                  value={selectedDomainOption}
                  onChange={e => handleDomainOptionChange(e.target.value)}
                  options={[
                    {
                      value: "dhcp",
                      label: t("SettingsNetwork.Domain.Options.DhcpProvided"),
                    },
                    { value: "local", label: t("SettingsNetwork.Domain.Options.Local") },
                    {
                      value: "custom",
                      label: t("SettingsNetwork.Domain.Options.Custom"),
                    },
                  ]}
                />
              </div>
            </SettingsItem>
            {selectedDomainOption === "custom" && (
              <div className="mt-2 w-1/3 border-l border-slate-800/10 pl-4 dark:border-slate-300/20">
                <InputFieldWithLabel
                  size="SM"
                  type="text"
                  label={t("SettingsNetwork.Domain.Custom.Label")}
                  placeholder={t("SettingsNetwork.Domain.Custom.Placeholder")}
                  value={customDomain}
                  onChange={e => handleCustomDomainChange(e.target.value)}
                />
              </div>
            )}
          </div>
          <div className="space-y-4">
            <SettingsItem
              title={t("SettingsNetwork.Mdns.Title")}
              description={t("SettingsNetwork.Mdns.Description")}
            >
              <Checkbox
                checked={draft?.mdnsMode === MdnsMode.ENABLED}
                onChange={e => handleMdnsChange(e.target.checked)}
              />
            </SettingsItem>
          </div>

          <div className="space-y-4">
            <SettingsItem
              title={t("SettingsNetwork.TimeSync.Title")}
              description={t("SettingsNetwork.TimeSync.Description")}
            >
              <div className="flex w-full items-end gap-2">
                <div className="min-w-0 flex-1 space-y-2">
                  {draft?.ntpServers.length === 0 && (
                    <div className="flex min-h-9 items-center text-sm text-slate-600 dark:text-slate-400">
                      {t("SettingsNetwork.TimeSync.Automatic")}
                    </div>
                  )}
                  {draft?.ntpServers.map((server, index) => (
                    <div key={index} className="flex items-center gap-2">
                      <InputField
                        type="text"
                        size="SM"
                        aria-label={t("SettingsNetwork.TimeSync.Server", { number: index + 1 })}
                        value={server}
                        placeholder={t("SettingsNetwork.TimeSync.Placeholder")}
                        onChange={e => {
                          const ntpServers = [...draft.ntpServers];
                          ntpServers[index] = e.target.value.replace(/\s/g, "");
                          setEdit({ ...draft, ntpServers });
                        }}
                      />
                      <Button
                        type="button"
                        size="SM"
                        theme="light"
                        text={
                          <>
                            <span aria-hidden="true">−</span>
                            <span className="sr-only">
                              {t("SettingsNetwork.TimeSync.Remove", { number: index + 1 })}
                            </span>
                          </>
                        }
                        onClick={() =>
                          setEdit({
                            ...draft,
                            ntpServers: draft.ntpServers.filter((_, i) => i !== index),
                          })
                        }
                      />
                    </div>
                  ))}
                </div>
                <Button
                  type="button"
                  size="SM"
                  theme="light"
                  text={
                    <>
                      <span aria-hidden="true">+</span>
                      <span className="sr-only">{t("SettingsNetwork.TimeSync.Add")}</span>
                    </>
                  }
                  onClick={() => {
                    if (draft) setEdit({ ...draft, ntpServers: [...draft.ntpServers, ""] });
                  }}
                />
              </div>
            </SettingsItem>
          </div>
        </div>

        <div className="h-px w-full bg-slate-800/10 dark:bg-slate-300/20" />

        <div className="space-y-4">
          <SettingsItem
            title={t("SettingsNetwork.IPv4Mode.Title")}
            description={t("SettingsNetwork.IPv4Mode.Description")}
          >
            <SelectMenuBasic
              size="SM"
              value={draft && String(draft.ipv4Mode)}
              onChange={e => handleIpv4ModeChange(e.target.value)}
              options={[
                { value: String(Ipv4Mode.DHCP), label: t("SettingsNetwork.IPv4Mode.Options.DHCP") },
                {
                  value: String(Ipv4Mode.STATIC),
                  label: t("SettingsNetwork.IPv4Mode.Options.Static"),
                },
                {
                  value: String(Ipv4Mode.DISABLED),
                  label: t("SettingsNetwork.IPv4Mode.Options.Disabled"),
                },
              ]}
            />
          </SettingsItem>
          {draft !== undefined && draft.ipv4Mode !== Ipv4Mode.DISABLED && (
            <AutoHeight>
              {draft.ipv4Mode === Ipv4Mode.STATIC ? (
                <GridCard>
                  <IPv4StaticForm
                    onChange={handleIpv4StaticChange}
                    staticConfig={draft.ipv4Static}
                  ></IPv4StaticForm>
                </GridCard>
              ) : ethernetState === undefined ? (
                <GridCard>
                  <div className="p-4">
                    <div className="space-y-4">
                      <h3 className="text-base font-bold text-slate-900 dark:text-white">
                        {t("SettingsNetwork.Dhcp.Headline")}
                      </h3>
                      <div className="animate-pulse space-y-3">
                        <div className="h-4 w-1/3 rounded bg-slate-200 dark:bg-slate-700" />
                        <div className="h-4 w-1/2 rounded bg-slate-200 dark:bg-slate-700" />
                        <div className="h-4 w-1/3 rounded bg-slate-200 dark:bg-slate-700" />
                      </div>
                    </div>
                  </div>
                </GridCard>
              ) : ethernetState.dhcpLease?.ip ? (
                <DhcpLeaseCard
                  lease={ethernetState.dhcpLease}
                  uptimeSecs={bootReference}
                  setShowRenewLeaseConfirm={setShowRenewLeaseConfirm}
                />
              ) : (
                <EmptyCard
                  IconElm={LuEthernetPort}
                  headline={t("SettingsNetwork.Dhcp.Empty.Headline")}
                  description={t("SettingsNetwork.Dhcp.Empty.Description")}
                />
              )}
            </AutoHeight>
          )}
        </div>
        <div className="space-y-4">
          <SettingsItem
            title={t("SettingsNetwork.IPv6Mode.Title")}
            description={t("SettingsNetwork.IPv6Mode.Description")}
          >
            <SelectMenuBasic
              size="SM"
              value={draft && String(draft.ipv6Mode)}
              onChange={e => handleIpv6ModeChange(e.target.value)}
              options={[
                {
                  value: String(Ipv6Mode.DISABLED),
                  label: t("SettingsNetwork.IPv6Mode.Options.Disabled"),
                },
                {
                  value: String(Ipv6Mode.SLAAC),
                  label: t("SettingsNetwork.IPv6Mode.Options.Slaac"),
                },
                // DHCPV6 / SLAAC_AND_DHCPV6 / STATIC / LINK_LOCAL exist on
                // the wire but have never been offered here.
              ]}
            />
          </SettingsItem>
          {draft !== undefined && draft.ipv6Mode !== Ipv6Mode.DISABLED && (
            <AutoHeight>
              {ethernetState === undefined ? (
                <GridCard>
                  <div className="p-4">
                    <div className="space-y-4">
                      <h3 className="text-base font-bold text-slate-900 dark:text-white">
                        {t("SettingsNetwork.IPv6.Headline")}
                      </h3>
                      <div className="animate-pulse space-y-3">
                        <div className="h-4 w-1/3 rounded bg-slate-200 dark:bg-slate-700" />
                        <div className="h-4 w-1/2 rounded bg-slate-200 dark:bg-slate-700" />
                        <div className="h-4 w-1/3 rounded bg-slate-200 dark:bg-slate-700" />
                      </div>
                    </div>
                  </div>
                </GridCard>
              ) : ethernetState.ipv6Addresses.length > 0 || ethernetState.ipv6LinkLocal ? (
                <Ipv6NetworkCard networkState={ethernetState} uptimeSecs={bootReference} />
              ) : (
                <EmptyCard
                  IconElm={LuEthernetPort}
                  headline={t("SettingsNetwork.IPv6.Empty.Headline")}
                  description={t("SettingsNetwork.IPv6.Empty.Description")}
                />
              )}
            </AutoHeight>
          )}

          <Button
            size="SM"
            theme="primary"
            disabled={!dirty}
            text={t("SettingsNetwork.SaveButton")}
            onClick={() => draft && void save(draft)}
          />
        </div>
      </Fieldset>
      <ConfirmDialog
        open={showRenewLeaseConfirm}
        onClose={() => setShowRenewLeaseConfirm(false)}
        title={t("SettingsNetwork.RenewLease.Title")}
        description={t("SettingsNetwork.RenewLease.Description")}
        variant="danger"
        confirmText={t("SettingsNetwork.RenewLease.ConfirmText")}
        onConfirm={() => {
          void handleRenewLease();
          setShowRenewLeaseConfirm(false);
        }}
      />
    </>
  );
}
