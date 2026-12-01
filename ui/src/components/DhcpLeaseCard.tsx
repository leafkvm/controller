import { LuRefreshCcw } from "react-icons/lu";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/Button";
import { GridCard } from "@/components/Card";
import { LifeTimeLabel } from "@/routes/devices.$id.settings.network";
import { bootUsecToDate } from "@/lib/bootTime";
import type { DhcpLease } from "@/api/gen/network_pb";

/**
 * `DhcpLease` is a much smaller message than the old JSON-RPC lease blob:
 * it carries only what systemd-networkd exposes (ip, netmask, broadcast,
 * routers, dns servers, server id, the acquisition and expiry times). The
 * rows for domain, hostname, NTP servers, MTU, TTL and the BOOTP fields
 * have no successor and are gone.
 */
export default function DhcpLeaseCard({
  lease,
  uptimeSecs = null,
  setShowRenewLeaseConfirm,
  compact = false,
}: {
  lease: DhcpLease;
  uptimeSecs?: number | null;
  setShowRenewLeaseConfirm?: (show: boolean) => void;
  compact?: boolean;
}) {
  const { t } = useTranslation();
  const acquired =
    !compact && lease.leaseTimestampUsec
      ? bootUsecToDate(lease.leaseTimestampUsec, uptimeSecs)
      : null;
  const expires =
    !compact && lease.leaseExpiryUsec ? bootUsecToDate(lease.leaseExpiryUsec, uptimeSecs) : null;

  return (
    <GridCard>
      <div className="animate-fadeIn p-4 opacity-0 animation-duration-500 text-black dark:text-white">
        <div className="space-y-3">
          {!compact && (
            <h3 className="text-base font-bold text-slate-900 dark:text-white">
              {t("SettingsNetwork.Dhcp.Headline")}
            </h3>
          )}

          <div className="flex gap-x-6 gap-y-2">
            <div className="flex-1 space-y-2">
              {lease.ip && (
                <div
                  className={`flex justify-between border-slate-800/10 dark:border-slate-300/20 ${compact ? "" : "pt-2"}`}
                >
                  <span className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.IPv4.Address")}
                  </span>
                  <span className="text-sm font-medium">{lease.ip}</span>
                </div>
              )}

              {lease.netmask && (
                <div className="flex justify-between border-t border-slate-800/10 pt-2 dark:border-slate-300/20">
                  <span className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.IPv4.Netmask")}
                  </span>
                  <span className="text-sm font-medium">{lease.netmask}</span>
                </div>
              )}

              {!compact && lease.dnsServers.length > 0 && (
                <div className="flex justify-between border-t border-slate-800/10 pt-2 dark:border-slate-300/20">
                  <span className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.IPv4.DnsServers")}
                  </span>
                  <span className="text-right text-sm font-medium">
                    {lease.dnsServers.map(dns => (
                      <div key={dns}>{dns}</div>
                    ))}
                  </span>
                </div>
              )}

              {!compact && lease.broadcast && (
                <div className="flex justify-between border-t border-slate-800/10 pt-2 dark:border-slate-300/20">
                  <span className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.Dhcp.Fields.Broadcast")}
                  </span>
                  <span className="text-sm font-medium">{lease.broadcast}</span>
                </div>
              )}
            </div>

            <div className="flex-1 space-y-2">
              {lease.routers.length > 0 && (
                <div className={`flex justify-between ${compact ? "" : "pt-2"}`}>
                  <span className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.IPv4.Gateway")}
                  </span>
                  <span className="text-right text-sm font-medium">
                    {lease.routers.map(router => (
                      <div key={router}>{router}</div>
                    ))}
                  </span>
                </div>
              )}

              {compact && lease.dnsServers.length > 0 && (
                <div className="flex justify-between border-t border-slate-800/10 pt-2 dark:border-slate-300/20">
                  <span className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.IPv4.DnsServers")}
                  </span>
                  <span className="text-right text-sm font-medium">
                    {lease.dnsServers.map(dns => (
                      <div key={dns}>{dns}</div>
                    ))}
                  </span>
                </div>
              )}

              {!compact && lease.serverId && (
                <div className="flex justify-between border-t border-slate-800/10 pt-2 dark:border-slate-300/20">
                  <span className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.Dhcp.Fields.Server")}
                  </span>
                  <span className="text-sm font-medium">{lease.serverId}</span>
                </div>
              )}

              {acquired && (
                <div className="flex justify-between gap-x-4 border-t border-slate-800/10 pt-2 dark:border-slate-300/20">
                  <span className="shrink-0 text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.Dhcp.Fields.LeaseAcquired")}
                  </span>
                  <span className="text-right">
                    <LifeTimeLabel date={acquired} />
                  </span>
                </div>
              )}

              {expires && (
                <div className="flex justify-between gap-x-4 border-t border-slate-800/10 pt-2 dark:border-slate-300/20">
                  <span className="shrink-0 text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsNetwork.Dhcp.Fields.LeaseExpires")}
                  </span>
                  <span className="text-right">
                    <LifeTimeLabel date={expires} />
                  </span>
                </div>
              )}
            </div>
          </div>

          {!compact && setShowRenewLeaseConfirm && (
            <div>
              <Button
                size="SM"
                theme="light"
                className="text-red-500"
                text={t("SettingsNetwork.RenewLease.Button")}
                LeadingIcon={LuRefreshCcw}
                onClick={() => setShowRenewLeaseConfirm(true)}
              />
            </div>
          )}
        </div>
      </div>
    </GridCard>
  );
}
