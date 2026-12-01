import { useTranslation } from "react-i18next";

import { SearchableSelect, type SearchableOption } from "./SearchableSelect";

const PRESETS = [250, 500, 1000, 2000, 5000, 10000, 20000, 30000, 45000];

/** Search presets or enter an exact rate. Only selecting/Enter commits. */
export function BitratePicker({
  value,
  onChange,
}: {
  value: number | undefined;
  onChange: (kbps: number) => void;
}) {
  const { t } = useTranslation();
  const label = (kbps: number) => `${kbps / 1000} Mbit/s`;
  const option = (kbps: number): SearchableOption => ({
    id: String(kbps),
    label: label(kbps),
    selected: kbps === value,
    onSelect: () => onChange(kbps),
  });
  return (
    <SearchableSelect
      label={value === undefined ? undefined : label(value)}
      ariaLabel={t("SettingsEncoding.Bitrate.TargetTitle")}
      searchPlaceholder={t("SettingsEncoding.Bitrate.Enter")}
      emptyText={t("SettingsEncoding.Bitrate.Range")}
      search={query => {
        const q = query.trim();
        const choices = [...new Set([...PRESETS, ...(value === undefined ? [] : [value])])].sort(
          (a, b) => a - b,
        );
        if (!q) return choices.map(option);
        const mbps = /^\d+(?:[.,]\d{1,3})?$/.test(q) ? Number(q.replace(",", ".")) : NaN;
        const kbps = Math.round(mbps * 1000);
        if (!Number.isFinite(kbps) || kbps < 100 || kbps > 60000) return [];
        return [
          option(kbps),
          ...choices.filter(c => c !== kbps && String(c / 1000).startsWith(q)).map(option),
        ];
      }}
    />
  );
}
