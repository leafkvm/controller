import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";

import type { NetworkState } from "@/api/gen/network_pb";
import { bootUsecToDate } from "@/lib/bootTime";

import { LifeTimeLabel } from "../routes/devices.$id.settings.network";

import { GridCard } from "./Card";

function addressLabelKey(address: string): "UniqueLocal" | "Global" | "Address" {
  // Unique Local Unicast (fc00::/7 -> fc00::..fdff::).
  if (/^f[cd][0-9a-f]{0,2}:/i.test(address)) {
    return "UniqueLocal";
  }
  // Global Unicast (2000::/3 -> 2000::..3fff::).
  if (/^[23][0-9a-f]{0,3}:/i.test(address)) {
    return "Global";
  }
  return "Address";
}

export default function Ipv6NetworkCard({
  networkState,
  uptimeSecs,
}: {
  networkState: NetworkState;
  /** Device uptime, needed to turn networkd's CLOCK_BOOTTIME lifetimes
   * into wall-clock instants. `null` renders them as unavailable. */
  uptimeSecs: number | null;
}) {
  const { t } = useTranslation();

  const rows: { key: string; label: string; value: ReactNode }[] = [];

  if (networkState.ipv6LinkLocal) {
    rows.push({
      key: `link-local-${networkState.ipv6LinkLocal}`,
      label: t("SettingsNetwork.IPv6Card.LinkLocal"),
      value: <span className="text-sm font-medium break-all">{networkState.ipv6LinkLocal}</span>,
    });
  }

  for (const addr of networkState.ipv6Addresses) {
    const labelKey = addressLabelKey(addr.address);
    rows.push({
      key: `addr-${addr.address}`,
      label: t(`SettingsNetwork.IPv6Card.${labelKey}`),
      value: <span className="text-sm font-medium break-all">{addr.address}</span>,
    });

    if (addr.validLifetimeUsec !== undefined) {
      rows.push({
        key: `valid-${addr.address}`,
        label: t("SettingsNetwork.IPv6Card.ValidLifetime"),
        value: <LifeTimeLabel date={bootUsecToDate(addr.validLifetimeUsec, uptimeSecs)} />,
      });
    }

    if (addr.preferredLifetimeUsec !== undefined) {
      rows.push({
        key: `preferred-${addr.address}`,
        label: t("SettingsNetwork.IPv6Card.PreferredLifetime"),
        value: <LifeTimeLabel date={bootUsecToDate(addr.preferredLifetimeUsec, uptimeSecs)} />,
      });
    }
  }

  return (
    <GridCard>
      <div className="animate-fadeIn p-4 text-black opacity-0 animation-duration-500 dark:text-white">
        <div className="space-y-3">
          <h3 className="text-base font-bold text-slate-900 dark:text-white">
            {t("SettingsNetwork.IPv6Card.Title")}
          </h3>

          <div className="space-y-2">
            {rows.map((row, index) => (
              <div
                key={row.key}
                className={
                  index === 0
                    ? "flex justify-between gap-x-4 pt-2"
                    : "flex justify-between gap-x-4 border-t border-slate-800/10 pt-2 dark:border-slate-300/20"
                }
              >
                <span className="shrink-0 text-sm text-slate-600 dark:text-slate-400">
                  {row.label}
                </span>
                <span className="text-right">{row.value}</span>
              </div>
            ))}
          </div>
        </div>
      </div>
    </GridCard>
  );
}
