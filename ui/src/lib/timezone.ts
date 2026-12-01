import type { TimezoneInfo } from "@/api/gen/system_pb";
import { fold, matchRank } from "@/lib/search";

// "GMT+8" style offset of `timeZone` right now, or "" when this browser's
// ICU does not know the name (the device's tzdata may be newer).
export function zoneOffsetLabel(timeZone: string, at = new Date()) {
  return zoneNamePart(timeZone, "en-US", "shortOffset", at);
}

function zoneNamePart(
  timeZone: string,
  locale: string,
  timeZoneName: Intl.DateTimeFormatOptions["timeZoneName"],
  at: Date,
) {
  try {
    const parts = new Intl.DateTimeFormat(locale, { timeZone, timeZoneName });
    return parts.formatToParts(at).find(p => p.type === "timeZoneName")?.value ?? "";
  } catch {
    return "";
  }
}

// The city part of a zone name: "America/Argentina/Buenos_Aires" -> "Buenos Aires".
export function zoneCity(name: string) {
  return name.slice(name.lastIndexOf("/") + 1).replaceAll("_", " ");
}

export interface ZoneEntry {
  name: string;
  countries: string[]; // ISO codes
  comment: string;
  aliases: string[];
  offset: string; // "GMT+8"
  // The browser's generic name and the country names, in the UI language.
  generic: string;
  countryNames: string[];
  // Searchable texts with the rank a prefix match on them earns (lower
  // sorts first); `alias` marks the city names that come from aliases,
  // `country` the index of the country a text names.
  keys: { text: string; rank: number; alias?: string; country?: number }[];
}

// A zone covers up to two dozen countries (America/Puerto_Rico), too many
// for one line; the rest are counted.
const SHOWN_COUNTRIES = 3;

// A zone's countries as one line, e.g. "Germany, Denmark, Norway +2". A
// matched country past the cut takes the last slot, so a search for it
// shows why the zone was found.
export function zoneCountries(entry: ZoneEntry, matchedCountry?: number) {
  const names = entry.countryNames;
  const shown =
    matchedCountry !== undefined && matchedCountry >= SHOWN_COUNTRIES
      ? [...names.slice(0, SHOWN_COUNTRIES - 1), names[matchedCountry]]
      : names.slice(0, SHOWN_COUNTRIES);
  const rest = names.length - shown.length;
  return shown.join(", ") + (rest > 0 ? ` +${rest}` : "");
}

// Zone names hold one city per zone, so a person's own city or country is
// usually not in them. The search also covers the aliases (more cities),
// the countries and the generic zone names, each in the UI language and
// in English, plus tzdata's comment.
export function buildZoneEntries(zones: TimezoneInfo[], language: string): ZoneEntry[] {
  const locales = [...new Set([language.replaceAll("_", "-"), "en"])];
  const regionNames = locales.flatMap(locale => {
    try {
      return [new Intl.DisplayNames([locale], { type: "region" })];
    } catch {
      return [];
    }
  });
  const regionName = (names: Intl.DisplayNames, code: string) => {
    try {
      return names.of(code) ?? code;
    } catch {
      return code;
    }
  };
  const now = new Date();

  return zones.map(zone => {
    const generic = locales.map(locale => zoneNamePart(zone.name, locale, "longGeneric", now));
    const countries = regionNames.map(names => zone.countries.map(c => regionName(names, c)));
    const keys: ZoneEntry["keys"] = [
      { text: zoneCity(zone.name), rank: 0 },
      { text: zone.name, rank: 3 },
      ...zone.aliases.flatMap(alias => [
        { text: zoneCity(alias), rank: 1, alias: zoneCity(alias) },
        { text: alias, rank: 3, alias },
      ]),
      ...countries.flatMap(names => names.map((text, country) => ({ text, rank: 1, country }))),
      ...generic.filter(Boolean).map(text => ({ text, rank: 2 })),
      ...(zone.comment ? [{ text: zone.comment, rank: 2 }] : []),
    ];
    return {
      name: zone.name,
      countries: zone.countries,
      comment: zone.comment,
      aliases: zone.aliases,
      offset: zoneOffsetLabel(zone.name, now),
      generic: generic[0] ?? "",
      countryNames: countries[0] ?? zone.countries,
      keys: keys.map(key => ({ ...key, text: fold(key.text) })),
    };
  });
}

export interface ZoneMatch {
  entry: ZoneEntry;
  // The alias city the query matched, worth showing since the entry's own
  // name does not explain the hit (searching "copenhagen" -> Europe/Berlin).
  alias?: string;
  countries: string; // zoneCountries() for this match
}

// The browser locale's country ("en-US" -> "US"), if it names or implies one.
function browserRegion() {
  try {
    return new Intl.Locale(navigator.language).maximize().region;
  } catch {
    return undefined;
  }
}

// Entries matching `query`, best first: a prefix of a key, then a prefix
// of a word inside a key, then anywhere. Ties go to zones of the browser
// locale's country (America/New_York over America/Toronto for "eastern
// time" in en-US), then to a country's main zones — tzdata writes
// sub-areas as "Region - subarea" ("Eastern - IN (most areas)" against
// New_York's "Eastern (most areas)") — then to zones with more aliases, a
// fair proxy for how much a zone is used, then to list order.
export function searchZones(entries: ZoneEntry[], query: string): ZoneMatch[] {
  const needle = fold(query.trim());
  if (!needle) return entries.map(entry => ({ entry, countries: zoneCountries(entry) }));
  const region = browserRegion();
  const main = (entry: ZoneEntry) => Number(!entry.comment.includes(" - "));
  const local = (entry: ZoneEntry) =>
    Number(region !== undefined && entry.countries.includes(region));
  const scored = entries.flatMap((entry, index) => {
    let best: { score: number; alias?: string; country?: number } | undefined;
    for (const key of entry.keys) {
      const rank = matchRank(key.text, needle);
      const score = rank === undefined ? undefined : rank * 10 + key.rank;
      if (score !== undefined && (!best || score < best.score)) best = { score, ...key };
    }
    // An alias already visible in the generic name ("Pacific" in "Pacific
    // Time", from US/Pacific) explains nothing.
    if (!best) return [];
    const countries = zoneCountries(entry, best.country);
    const shown = fold(`${entry.generic} ${countries}`);
    const alias = best.alias && !shown.includes(fold(best.alias)) ? best.alias : undefined;
    return [{ entry, alias, countries, score: best.score, index }];
  });
  scored.sort(
    (a, b) =>
      a.score - b.score ||
      local(b.entry) - local(a.entry) ||
      main(b.entry) - main(a.entry) ||
      b.entry.aliases.length - a.entry.aliases.length ||
      a.index - b.index,
  );
  return scored.map(({ entry, alias, countries }) => ({ entry, alias, countries }));
}
