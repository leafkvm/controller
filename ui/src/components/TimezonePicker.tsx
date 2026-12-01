import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import type { TimezoneInfo } from "@/api/gen/system_pb";
import { buildZoneEntries, searchZones, zoneCountries, type ZoneEntry } from "@/lib/timezone";
import { SearchableSelect, type SearchableOption } from "@components/SearchableSelect";

interface TimezonePickerProps {
  // Unset = the device has never been given a zone.
  value: string | undefined;
  zones: TimezoneInfo[];
  // Pinned on top, even while searching. Picking it sets the canonical
  // name, even when the browser reports an alias.
  browserZone: string | null;
  // The configured zone has not arrived yet.
  loading?: boolean;
  onChange: (zone: string) => void;
}

export function TimezonePicker({
  value,
  zones,
  browserZone,
  loading,
  onChange,
}: TimezonePickerProps) {
  const { t, i18n } = useTranslation();
  // Offsets and generic names only change at DST transitions; building
  // the index once per opening keeps 300-odd Intl calls off every keystroke.
  const [openings, setOpenings] = useState(0);
  const entries = useMemo(
    () => buildZoneEntries(zones, i18n.language),
    [zones, i18n.language, openings], // eslint-disable-line react-hooks/exhaustive-deps
  );
  // A zone may be known by an alias (a browser may report Asia/Calcutta,
  // and such a name may be configured); it is the same entry.
  const entryOf = (zone: string | null | undefined): ZoneEntry | undefined =>
    zone ? entries.find(e => e.name === zone || e.aliases.includes(zone)) : undefined;
  const fallback = (zone: string): ZoneEntry => ({
    name: zone,
    countries: [],
    comment: "",
    aliases: [],
    offset: "",
    generic: "",
    countryNames: [],
    keys: [],
  });
  const current = value === undefined ? undefined : (entryOf(value) ?? fallback(value));
  const browser = browserZone ? (entryOf(browserZone) ?? fallback(browserZone)) : undefined;

  // Name and offset, then the generic name and the countries on a line
  // each. A matched alias city goes after the name, since the name itself
  // does not explain the hit.
  const option = (entry: ZoneEntry, id: string, countries: string, alias?: string) =>
    ({
      id,
      label: (
        <>
          {entry.name.replaceAll("_", " ")}
          {alias && <span className="text-slate-500 dark:text-slate-400"> ({alias})</span>}
        </>
      ),
      aside: entry.offset,
      lines: [entry.generic, countries].filter(Boolean),
      selected: entry === current,
      onSelect: () => onChange(entry.name),
    }) satisfies SearchableOption;

  return (
    <SearchableSelect
      label={
        loading
          ? undefined
          : current
            ? current.name.replaceAll("_", " ")
            : t("SettingsGeneral.Timezone.NotSet")
      }
      placeholder={!current}
      pinned={
        browser && {
          heading: t("SettingsGeneral.Timezone.ThisBrowser"),
          // Its own id: the same zone is also in the full list.
          options: [option(browser, "browser", zoneCountries(browser))],
        }
      }
      heading={browser ? t("SettingsGeneral.Timezone.All") : undefined}
      search={query =>
        searchZones(
          // A configured name tzdata no longer lists still has to show as selected.
          current && !entries.includes(current) ? [current, ...entries] : entries,
          query,
        ).map(({ entry, alias, countries }) => option(entry, entry.name, countries, alias))
      }
      searchPlaceholder={t("SettingsGeneral.Timezone.Search")}
      emptyText={t("SettingsGeneral.Timezone.NoMatch")}
      contentClassName="w-80"
      onOpenChange={open => open && setOpenings(n => n + 1)}
    />
  );
}
