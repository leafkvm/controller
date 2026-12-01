// The image catalog under "Mount from URL": a YAML tree of images published
// on the LeafKVM website, so the list can change without a firmware update.
// It is fetched every time the dialog opens; the last good copy is kept in
// localStorage so the list shows at once (and when the site is unreachable).
//
// Format (version 1), documented in the published file's header:
//   version: 1
//   items: [node]   node: name, description?, icon? (top level only;
//                   relative to the catalog URL), and url (an image) or
//                   items (a folder, any depth). name and description are a
//                   string or a per-language map with an "en" fallback.
//   mirrors: [group] group: prefix, name? (what to call the prefix itself;
//                   default "Official"), sites: [{name, prefix}]. An image
//                   whose url starts with a group's prefix can also be
//                   fetched from each site, the prefix swapped for the
//                   site's; the longest matching prefix wins.
import { useEffect, useState } from "react";
import { load, FAILSAFE_SCHEMA } from "js-yaml";

export const IMAGE_CATALOG_URL = "https://kvm.rs/storage-image-catalog/images.yaml";

const FORMAT_VERSION = "1";
const CACHE_KEY = "leafkvm.imageCatalog";

export type Localized = string | Record<string, string>;

export interface CatalogNode {
  name: Localized;
  description?: Localized;
  /** Absolute URL; top-level nodes only. */
  icon?: string;
  /** Set on images; folders have `items` instead. */
  url?: string;
  items?: CatalogNode[];
}

export interface MirrorSite {
  name: Localized;
  prefix: string;
}

export interface MirrorGroup {
  prefix: string;
  /** What to call `prefix` itself; unset means the official site. */
  name?: Localized;
  sites: MirrorSite[];
}

export interface Catalog {
  items: CatalogNode[];
  mirrors: MirrorGroup[];
}

/** One place to fetch an image from. */
export interface ImageSource {
  /** Unset for the official site. */
  name?: Localized;
  url: string;
}

/**
 * Where `url` can be fetched from: itself first, then the sites of the
 * mirror group with the longest prefix it starts with. Just itself when
 * no group matches.
 */
export function imageSources(url: string, mirrors: MirrorGroup[]): ImageSource[] {
  let group: MirrorGroup | undefined;
  for (const g of mirrors) {
    if (url.startsWith(g.prefix) && g.prefix.length > (group?.prefix.length ?? -1)) group = g;
  }
  const own: ImageSource = { name: group?.name, url };
  if (!group) return [own];
  const rest = url.slice(group.prefix.length);
  return [own, ...group.sites.map(site => ({ name: site.name, url: site.prefix + rest }))];
}

/** `value` in `lang`, else English, else any language it has. */
export function localized(value: Localized | undefined, lang: string): string {
  if (value === undefined || typeof value === "string") return value ?? "";
  return value[lang] ?? value.en ?? Object.values(value)[0] ?? "";
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asLocalized(value: unknown): Localized | undefined {
  if (typeof value === "string") return value;
  if (!isRecord(value)) return undefined;
  const entries = Object.entries(value).filter(([, v]) => typeof v === "string");
  return entries.length ? (Object.fromEntries(entries) as Record<string, string>) : undefined;
}

function webUrl(value: unknown, base: string, schemes: string[]): string | undefined {
  if (typeof value !== "string") return undefined;
  try {
    const url = new URL(value, base);
    return schemes.includes(url.protocol) ? url.href : undefined;
  } catch {
    return undefined;
  }
}

/** Keeps the well-formed nodes; a folder left empty is dropped too. */
function normalize(raw: unknown, base: string, top: boolean): CatalogNode | null {
  if (!isRecord(raw)) return null;
  const name = asLocalized(raw.name);
  if (!name) return null;
  const node: CatalogNode = { name, description: asLocalized(raw.description) };
  if (top) node.icon = webUrl(raw.icon, base, ["https:", "http:", "data:"]);
  const url = webUrl(raw.url, base, ["https:", "http:"]);
  if (url) {
    node.url = url;
    return node;
  }
  if (!Array.isArray(raw.items)) return null;
  node.items = raw.items.flatMap(item => normalize(item, base, false) ?? []);
  return node.items.length ? node : null;
}

function normalizeGroup(raw: unknown, base: string): MirrorGroup | null {
  if (!isRecord(raw) || !Array.isArray(raw.sites)) return null;
  const prefix = webUrl(raw.prefix, base, ["https:", "http:"]);
  if (!prefix) return null;
  const sites = raw.sites.flatMap(site => {
    if (!isRecord(site)) return [];
    const name = asLocalized(site.name);
    const sitePrefix = webUrl(site.prefix, base, ["https:", "http:"]);
    return name && sitePrefix ? [{ name, prefix: sitePrefix }] : [];
  });
  return sites.length ? { prefix, name: asLocalized(raw.name), sites } : null;
}

async function fetchCatalog(source: string, signal: AbortSignal): Promise<Catalog> {
  const response = await fetch(source, { cache: "no-cache", signal });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const text = await response.text();
  // Every scalar as a string: version names like 26.10 must not become numbers.
  const doc = load(text, { schema: FAILSAFE_SCHEMA });
  if (!isRecord(doc) || doc.version !== FORMAT_VERSION || !Array.isArray(doc.items)) {
    throw new Error(`not a version ${FORMAT_VERSION} image catalog`);
  }
  return {
    items: doc.items.flatMap(item => normalize(item, source, true) ?? []),
    mirrors: Array.isArray(doc.mirrors)
      ? doc.mirrors.flatMap(group => normalizeGroup(group, source) ?? [])
      : [],
  };
}

interface Cached {
  source: string;
  catalog: Catalog;
}

function readCache(source: string): Catalog | null {
  try {
    const cached = JSON.parse(localStorage.getItem(CACHE_KEY) ?? "null") as Cached | null;
    return cached?.source === source && cached.catalog ? cached.catalog : null;
  } catch {
    return null;
  }
}

function writeCache(source: string, catalog: Catalog) {
  try {
    localStorage.setItem(CACHE_KEY, JSON.stringify({ source, catalog } satisfies Cached));
  } catch {
    // Storage full or blocked: the list just won't show instantly next time.
  }
}

/**
 * The catalog: the cached copy at once, replaced by a fresh one when it
 * arrives. `error` is set when refreshing failed (with or without a cache).
 */
export function useImageCatalog(source = IMAGE_CATALOG_URL) {
  const [catalog, setCatalog] = useState<Catalog | null>(() => (source ? readCache(source) : null));
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(!!source);

  useEffect(() => {
    if (!source) return;
    const controller = new AbortController();
    fetchCatalog(source, controller.signal)
      .then(fresh => {
        setCatalog(fresh);
        setError(null);
        writeCache(source, fresh);
      })
      .catch((e: unknown) => {
        if (controller.signal.aborted) return;
        setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [source]);

  return { catalog, error, loading };
}
