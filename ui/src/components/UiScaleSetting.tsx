import { useTranslation } from "react-i18next";

import { SettingsItem } from "../routes/devices.$id.settings";
import { UI_SCALES, UiScale, useSettingsStore } from "../hooks/stores";

import { SelectMenuBasic } from "./SelectMenuBasic";

/** This browser's UI scale (settings store), shown on the general page. */
export function UiScaleSetting() {
  const { t } = useTranslation();
  const uiScale = useSettingsStore(state => state.uiScale);
  const setUiScale = useSettingsStore(state => state.setUiScale);

  return (
    <SettingsItem
      title={t("SettingsAppearance.UiScale.Title")}
      description={t("SettingsAppearance.UiScale.Description")}
    >
      <SelectMenuBasic
        size="SM"
        label=""
        value={String(uiScale)}
        options={UI_SCALES.map(scale => ({
          value: String(scale),
          label: `${scale}%`,
        }))}
        onChange={e => setUiScale(Number(e.target.value) as UiScale)}
      />
    </SettingsItem>
  );
}
