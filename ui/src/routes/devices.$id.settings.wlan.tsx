import { useTranslation } from "react-i18next";

import { SettingsPageHeader } from "@components/SettingsPageheader";
import { SelectMenuBasic } from "@components/SelectMenuBasic";
import { WlanMode } from "@/api/gen/wlan_pb";
import { setProperty, useProperty } from "@/hooks/useProperty";

import { SettingsItem } from "./devices.$id.settings";
import SettingsWlanAp from "./devices.$id.settings.wlan.ap";
import SettingsWlanStation from "./devices.$id.settings.wlan.station";

export default function SettingsWlanRoute() {
  const { t } = useTranslation();
  // `wlan_config` is pushed on connect and on every change; scanning
  // progress is its own read-only property.
  const wlanConfig = useProperty("wlanConfig");
  const scanning = useProperty("wlanScanState")?.scanning ?? false;

  const wlanOptions = [
    { value: String(WlanMode.STATION), label: t("SettingsWlan.Options.Station") },
    { value: String(WlanMode.AP), label: t("SettingsWlan.Options.Ap") },
    { value: String(WlanMode.DISABLED), label: t("SettingsWlan.Options.Disabled") },
  ];

  const handleWlanOptionChange = async (value: string) => {
    // Read-modify-write: the AP config and the regulatory domain share this
    // message, and set_property replaces all of it.
    await setProperty("wlanConfig", { mode: Number(value) as WlanMode });
  };

  return (
    <div className="space-y-3">
      <div className="space-y-4">
        <SettingsPageHeader
          title={t("SettingsWlan.Title")}
          description={t("SettingsWlan.Description")}
          loading={scanning}
        />
        <SettingsItem
          title={t("SettingsWlan.Mode.Title")}
          description={t("SettingsWlan.Mode.Description")}
        >
          <SelectMenuBasic
            size="SM"
            label=""
            value={wlanConfig && String(wlanConfig.mode)}
            options={wlanOptions}
            onChange={e => void handleWlanOptionChange(e.target.value)}
          />
        </SettingsItem>

        {wlanConfig !== undefined && wlanConfig.mode !== WlanMode.DISABLED && (
          <div className="h-px w-full bg-slate-800/10 dark:bg-slate-300/20" />
        )}

        {wlanConfig?.mode === WlanMode.STATION && <SettingsWlanStation />}
        {wlanConfig?.mode === WlanMode.AP && <SettingsWlanAp />}
      </div>
    </div>
  );
}
