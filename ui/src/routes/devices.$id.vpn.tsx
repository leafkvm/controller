import { useTranslation } from "react-i18next";

import { SettingsPageHeader } from "@components/SettingsPageheader";

import TailscaleSettings from "./devices.$id.vpn.tailscale";

export default function SettingsVpnRoute() {
  const { t } = useTranslation();
  return (
    <div className="space-y-3">
      <SettingsPageHeader
        title={t("SettingsVpn.Title")}
        description={t("SettingsVpn.Description")}
      />
      <TailscaleSettings />
    </div>
  );
}
