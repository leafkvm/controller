import { useCallback, useMemo } from "react";
import { useTranslation } from "react-i18next";

import { fold, matchRank } from "@/lib/search";
import { setProperty, useProperty } from "@/hooks/useProperty";
import notifications from "@/notifications";
import { SearchableSelect } from "@components/SearchableSelect";

export function WlanCountry() {
  const { t, i18n } = useTranslation();

  // Both halves are pushed properties: the static per-build country list,
  // and the regulatory domain on `wlan_config` (`country` is the user
  // override, `autodetected_country` is read-only within the same message).
  const countryList = useProperty("wlanCountryList")?.countries;
  const wlanConfig = useProperty("wlanConfig");
  const wlanCountry = wlanConfig?.country ?? null;
  const autodetectedCountry = wlanConfig?.autodetectedCountry ?? null;

  const handleCountryChange = useCallback(
    async (country: string | null) => {
      // Read-modify-write: `wlan_config` also carries the mode and the whole
      // AP config, and set_property replaces the entire message.
      const outcome = await setProperty("wlanConfig", { country: country ?? undefined });
      if (!outcome.ok) return;
      notifications.success(t("WlanCountry.CountrySet"));
    },
    [t],
  );

  // Codes with their names in the UI language and in English, so either
  // name or the code finds a country.
  const countries = useMemo(() => {
    const namer = (locale: string) => {
      try {
        const names = new Intl.DisplayNames([locale], { type: "region" });
        return (code: string) => {
          try {
            return names.of(code) ?? code;
          } catch {
            return code; // not a region code ICU knows, e.g. "00"
          }
        };
      } catch {
        return (code: string) => code;
      }
    };
    // "00" is the world regulatory domain, not a region ICU names.
    const world = (name: (code: string) => string, worldwide: string) => (code: string) =>
      code === "00" ? worldwide : name(code);
    const local = world(namer(i18n.language.replaceAll("_", "-")), t("WlanCountry.World"));
    const english = world(namer("en"), "Worldwide");
    return (countryList ?? [])
      .map(code => ({
        code,
        name: local(code),
        keys: [code, local(code), english(code)].map(fold),
      }))
      .sort((a, b) => a.name.localeCompare(b.name, i18n.language.replaceAll("_", "-")));
  }, [countryList, i18n.language, t]);

  const auto = autodetectedCountry
    ? t("WlanCountry.AutoWithCurrent", { country: autodetectedCountry })
    : t("WlanCountry.Auto");

  return (
    <SearchableSelect
      label={
        countryList === undefined
          ? undefined
          : wlanCountry === null
            ? auto
            : `${countries.find(c => c.code === wlanCountry)?.name ?? wlanCountry} (${wlanCountry})`
      }
      pinned={{
        options: [
          {
            id: "auto",
            label: auto,
            selected: wlanCountry === null,
            onSelect: () => void handleCountryChange(null),
          },
        ],
      }}
      search={query => {
        const needle = fold(query.trim());
        return countries
          .flatMap(country => {
            const ranks = country.keys.map(key => matchRank(key, needle));
            const rank = Math.min(...ranks.map(r => r ?? Infinity));
            return rank === Infinity ? [] : [{ country, rank }];
          })
          .sort((a, b) => a.rank - b.rank)
          .map(({ country }) => ({
            id: country.code,
            label: country.name,
            aside: country.code,
            selected: wlanCountry === country.code,
            onSelect: () => void handleCountryChange(country.code),
          }));
      }}
      searchPlaceholder={t("WlanCountry.SearchCountry")}
      emptyText={t("WlanCountry.NoCountryFound")}
    />
  );
}
