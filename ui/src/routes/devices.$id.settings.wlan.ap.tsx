import { useState } from "react";
import { useTranslation } from "react-i18next";
import { create } from "@bufbuild/protobuf";

import { Button } from "@components/Button";
import { SelectMenuBasic } from "@components/SelectMenuBasic";
import InputField from "@components/InputField";
import Fieldset from "@components/Fieldset";
import { ApConfigSchema, WlanBand, WlanChannelWidth } from "@/api/gen/wlan_pb";
import { setProperty, useProperty } from "@/hooks/useProperty";

import { SettingsItem } from "./devices.$id.settings";

export default function SettingsWlanAp() {
  const { t } = useTranslation();
  const apConfig = useProperty("wlanConfig")?.ap;

  // Unsaved edits layered over the pushed value: with nothing pending the
  // form shows whatever `wlan_config` last broadcast, and a successful
  // save just drops the overlay.
  const [edit, setEdit] = useState<{ ssid: string; band: WlanBand; psk: string } | null>(null);
  const form = edit ?? {
    ssid: apConfig?.ssid ?? "",
    band: apConfig?.band ?? WlanBand.WLAN_BAND_2_4_GHZ,
    psk: apConfig?.psk ?? "",
  };
  const { ssid, band, psk } = form;

  const handleApConfigChange = async () => {
    // Read-modify-write twice over: `wlan_config` carries the mode and the
    // country beside `ap`, and `ap` itself carries `channel` /
    // `channel_width`, which this page does not expose — they are carried
    // through from the current value rather than reset.
    const outcome = await setProperty("wlanConfig", current => ({
      ...current,
      ap: create(ApConfigSchema, {
        ssid,
        band,
        // `psk` is optional: absent means an open AP. Clearing the field
        // therefore turns the AP open rather than storing an empty key.
        psk: psk === "" ? undefined : psk,
        channel: current.ap?.channel ?? 0,
        channelWidth: current.ap?.channelWidth ?? WlanChannelWidth.WLAN_CHANNEL_WIDTH_20_MHZ,
      }),
    }));
    if (!outcome.ok) return;
    // Hand the form back to the `property_update` broadcast.
    setEdit(null);
  };

  const bandOptions = [
    { value: String(WlanBand.WLAN_BAND_2_4_GHZ), label: "2.4GHz" },
    { value: String(WlanBand.WLAN_BAND_5_GHZ), label: "5GHz" },
  ];

  return (
    <Fieldset className="space-y-4" disabled={!apConfig}>
      <div className="space-y-4">
        <SettingsItem
          title={t("SettingsWlanAp.SSID")}
          description={t("SettingsWlanAp.SSIDDescription")}
        >
          <InputField
            size="SM"
            type="text"
            placeholder={t("SettingsWlanAp.Placeholder.EnterSSID")}
            value={ssid}
            onChange={e => setEdit({ ...form, ssid: e.target.value })}
          />
        </SettingsItem>
      </div>

      <div className="space-y-4">
        <SettingsItem
          title={t("SettingsWlanAp.Band")}
          description={t("SettingsWlanAp.BandDescription")}
        >
          <SelectMenuBasic
            size="SM"
            label=""
            value={String(band)}
            options={bandOptions}
            onChange={e => setEdit({ ...form, band: Number(e.target.value) as WlanBand })}
          />
        </SettingsItem>
      </div>

      <div className="space-y-4">
        <SettingsItem
          title={t("SettingsWlanAp.PSK")}
          description={t("SettingsWlanAp.PSKDescription")}
        >
          <InputField
            size="SM"
            type="text"
            placeholder={t("SettingsWlanAp.Placeholder.EnterPSK")}
            value={psk}
            onChange={e => setEdit({ ...form, psk: e.target.value })}
          />
        </SettingsItem>
      </div>

      <Button
        size="SM"
        theme="light"
        text={t("SettingsWlanAp.Save")}
        onClick={() => handleApConfigChange()}
      />
    </Fieldset>
  );
}
