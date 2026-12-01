import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronRightIcon } from "@heroicons/react/20/solid";

import Card from "@/components/Card";
import { Button } from "@components/Button";
import { formatters } from "@/utils";
import {
  CatalogNode,
  ImageSource,
  MirrorGroup,
  imageSources,
  localized,
  useImageCatalog,
} from "@/imageCatalog";
import { MirrorProbeEvent } from "@/api/gen/storage_pb";
import { requestValue } from "@/hooks/useKvmClient";
import { useKvmEvent } from "@/hooks/useProperty";

import { cx } from "@/tv";

/** What every level of the tree shares. */
interface TreeContext {
  expanded: ReadonlySet<string>;
  toggle: (key: string) => void;
  mirrors: MirrorGroup[];
  /** Selecting an image with mirrors: open the picker for it, titled
   * with its folders' names and its own ("Ubuntu 26.04 LTS Desktop amd64"). */
  pick: (image: { name: string; url: string }) => void;
  onSelect: (url: string) => void;
}

/**
 * The image catalog as a tree: folders expand in place, images have a
 * Select button. Only the top level carries icons. Selecting an image that
 * has mirrors first asks which site to fetch it from, in the tree's place.
 */
export default function ImageCatalog({ onSelect }: { onSelect: (url: string) => void }) {
  const { t } = useTranslation();
  const { catalog, error, loading } = useImageCatalog();
  // Expanded folders, by their index path ("0/2"); all start collapsed.
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [picking, setPicking] = useState<{ name: string; url: string } | null>(null);

  if (!catalog?.items.length) {
    if (loading) return <Status text={t("VirtualMedia.UrlView.catalogLoading")} />;
    if (error) return <Status text={t("VirtualMedia.UrlView.catalogUnavailable", { error })} />;
    return null;
  }

  const context: TreeContext = {
    expanded,
    toggle: key =>
      setExpanded(previous => {
        const next = new Set(previous);
        if (!next.delete(key)) next.add(key);
        return next;
      }),
    mirrors: catalog.mirrors,
    pick: setPicking,
    onSelect,
  };

  return (
    <div className="space-y-2">
      {picking && (
        <Card className="w-full p-2">
          <MirrorPicker
            name={picking.name}
            sources={imageSources(picking.url, catalog.mirrors)}
            onUse={chosen => {
              setPicking(null);
              onSelect(chosen);
            }}
            onCancel={() => setPicking(null)}
          />
        </Card>
      )}
      {/* Hidden, not unmounted, so Cancel comes back to where it was. */}
      <Card className={cx("max-h-80 w-full overflow-y-auto", picking && "hidden")}>
        <div role="tree" className="py-1">
          <Branch nodes={catalog.items} depth={0} prefix="" path={[]} context={context} />
        </div>
      </Card>
      {error && <Status text={t("VirtualMedia.UrlView.catalogStale")} />}
    </div>
  );
}

function Branch({
  nodes,
  depth,
  prefix,
  path,
  context,
}: {
  nodes: CatalogNode[];
  depth: number;
  prefix: string;
  /** The enclosing folders' names, outermost first. */
  path: string[];
  context: TreeContext;
}) {
  const { t, i18n } = useTranslation();
  const lang = i18n.resolvedLanguage ?? "en";

  return nodes.map((node, index) => {
    const key = `${prefix}${index}`;
    const name = localized(node.name, lang);
    const description = localized(node.description, lang);
    const open = context.expanded.has(key);
    const label = (
      <span className="flex min-w-0 items-center gap-x-1.5">
        {node.icon && <CatalogIcon src={node.icon} />}
        <span className="truncate font-medium text-black dark:text-white">{name}</span>
        {description && (
          <span className="truncate text-xs text-slate-500 dark:text-slate-400">{description}</span>
        )}
      </span>
    );
    // Children line up under their parent's name, past its chevron.
    const indent = { paddingLeft: `${0.5 + depth * 1.25}rem` };
    const url = node.url;

    if (!url) {
      return (
        <div key={key} role="treeitem" aria-expanded={open}>
          <button
            type="button"
            onClick={() => context.toggle(key)}
            style={indent}
            className="flex w-full items-center gap-x-1 py-1.5 pr-3 text-left text-sm hover:bg-slate-100 dark:hover:bg-slate-800/60"
          >
            <ChevronRightIcon
              className={cx(
                "h-4 w-4 shrink-0 text-slate-500 transition-transform",
                open && "rotate-90",
              )}
            />
            {label}
          </button>
          {open && node.items && (
            <div role="group">
              <Branch
                nodes={node.items}
                depth={depth + 1}
                prefix={`${key}/`}
                path={[...path, name]}
                context={context}
              />
            </div>
          )}
        </div>
      );
    }

    const sources = imageSources(url, context.mirrors);
    return (
      <div key={key} role="treeitem">
        <div
          title={url}
          style={indent}
          className="flex items-center justify-between gap-x-3 py-1 pr-3 text-sm hover:bg-slate-100 dark:hover:bg-slate-800/60"
        >
          <span className="flex min-w-0 items-center gap-x-1">
            {/* Where a folder's chevron would be, so names line up. */}
            <span className="w-4 shrink-0" />
            <span className="flex min-w-0 flex-col gap-y-0.5">
              {label}
              <span className="truncate text-xs text-slate-500 dark:text-slate-400">
                {fileName(url)}
              </span>
            </span>
          </span>
          <Button
            size="XS"
            theme="light"
            text={t("VirtualMedia.Common.select")}
            onClick={() =>
              sources.length > 1
                ? context.pick({ name: [...path, name].join(" "), url })
                : context.onSelect(url)
            }
          />
        </div>
      </div>
    );
  });
}

/**
 * Which site to fetch the image `name` from, the official one preselected. The
 * device probes them all while the user looks (probe_mirrors): ping for
 * each, and a HEAD for the five fastest, each shown as soon as it lands.
 */
function MirrorPicker({
  name,
  sources,
  onUse,
  onCancel,
}: {
  name: string;
  sources: ImageSource[];
  onUse: (url: string) => void;
  onCancel: () => void;
}) {
  const { t, i18n } = useTranslation();
  const lang = i18n.resolvedLanguage ?? "en";
  const [choice, setChoice] = useState(0);
  const [results, setResults] = useState<ReadonlyMap<string, MirrorProbeEvent>>(new Map());
  const [done, setDone] = useState(false);
  const [probeError, setProbeError] = useState<string | null>(null);
  const probeId = useRef<number | null>(null);
  // Results can overtake the response that names their probe.
  const early = useRef<MirrorProbeEvent[]>([]);

  const apply = useCallback((event: MirrorProbeEvent) => {
    if (event.done) setDone(true);
    else setResults(previous => new Map(previous).set(event.url, event));
  }, []);

  useKvmEvent("mirrorProbeEvent", event => {
    if (probeId.current === null) early.current.push(event);
    else if (event.probeId === probeId.current) apply(event);
  });

  const urls = sources.map(source => source.url).join("\n");
  useEffect(() => {
    let cancelled = false;
    void requestValue({ case: "probeMirrors", value: { urls: urls.split("\n") } }, "probeMirrors", {
      quiet: true,
    }).then(outcome => {
      if (cancelled) return;
      if (!outcome.ok) {
        setProbeError(outcome.error);
        return;
      }
      probeId.current = outcome.value.probeId;
      for (const event of early.current) if (event.probeId === probeId.current) apply(event);
      early.current = [];
    });
    return () => {
      cancelled = true;
    };
  }, [urls, apply]);

  // Every site should serve the same file: the size most of them report
  // (a tie goes to the official one) is the file's; a site reporting
  // another has a different or broken copy.
  const sizes = new Map<bigint, number>();
  for (const r of results.values()) {
    if (r.head?.size !== undefined) sizes.set(r.head.size, (sizes.get(r.head.size) ?? 0) + 1);
  }
  const official = results.get(sources[0].url)?.head?.size;
  let size: bigint | undefined;
  for (const [candidate, count] of sizes) {
    const best = size === undefined ? 0 : sizes.get(size)!;
    if (count > best || (count === best && candidate === official)) size = candidate;
  }

  /**
   * One short word or number for the row, how it bodes for a mount, and
   * the details for its tooltip.
   */
  function status(url: string): { text: string; verdict: Verdict; detail: string[] } {
    const result = results.get(url);
    const ping = result?.pingMs;
    const head = result?.head;
    const detail = [url];
    if (ping !== undefined) detail.push(t("VirtualMedia.UrlView.probePing", { ping }));
    if (head) {
      detail.push(`HEAD: HTTP ${head.status}, ${head.latencyMs} ms`);
      if (head.redirectedTo) detail.push(`→ ${head.redirectedTo}`);
      if (head.size !== undefined) detail.push(formatters.bytes(Number(head.size)));
    }
    const broken = (text: string) => ({ text, verdict: "broken" as const, detail });
    if (result?.error) {
      detail.push(result.error);
      return broken(t("VirtualMedia.UrlView.probeFailed"));
    }
    if (head) {
      if (head.status !== 200) return broken(`HTTP ${head.status}`);
      if (!head.acceptsRanges) return broken(t("VirtualMedia.UrlView.probeNoRanges"));
      // A different or broken copy of the file.
      if (head.size !== undefined && head.size !== size) {
        return broken(formatters.bytes(Number(head.size)));
      }
      return { text: `${head.latencyMs} ms`, verdict: "works", detail };
    }
    if (ping !== undefined) {
      // Reachable, but not among the fastest: never sent a HEAD.
      if (done) detail.push(t("VirtualMedia.UrlView.probeNotChecked"));
      return { text: `${ping} ms`, verdict: "unknown", detail };
    }
    if (probeError) return { text: "", verdict: "unknown", detail };
    if (done) return broken(t("VirtualMedia.UrlView.probeNoAnswer"));
    return { text: "…", verdict: "unknown", detail };
  }

  return (
    <div className="space-y-1.5">
      <div className="px-1">
        <div className="flex items-baseline justify-between gap-x-2">
          <span className="truncate text-sm font-medium text-black dark:text-white">{name}</span>
          {size !== undefined && (
            <span className="shrink-0 text-xs text-slate-600 tabular-nums dark:text-slate-400">
              {formatters.bytes(Number(size))}
            </span>
          )}
        </div>
        <div className="truncate text-xs text-slate-500 dark:text-slate-400">
          {fileName(sources[0].url)}
        </div>
      </div>
      <div role="radiogroup">
        {sources.map((source, index) => {
          const { text, verdict, detail } = status(source.url);
          return (
            <label
              key={source.url}
              title={detail.join("\n")}
              className="flex cursor-pointer items-center gap-x-2 rounded px-1 py-1 hover:bg-slate-100 dark:hover:bg-slate-800/60"
            >
              <input
                type="radio"
                name="image-source"
                checked={choice === index}
                onChange={() => setChoice(index)}
              />
              <span className="flex min-w-0 flex-col">
                <span className="truncate text-sm leading-tight font-medium text-black dark:text-white">
                  {source.name === undefined
                    ? t("VirtualMedia.UrlView.officialSource")
                    : localized(source.name, lang)}
                </span>
                <span className="truncate text-xs leading-tight text-slate-500 dark:text-slate-400">
                  {new URL(source.url).host}
                </span>
              </span>
              <span className={cx("ml-auto shrink-0 text-xs tabular-nums", VERDICT_CLASS[verdict])}>
                {text}
              </span>
            </label>
          );
        })}
      </div>
      {probeError && (
        <p className="text-xs text-amber-600 dark:text-amber-400">
          {t("VirtualMedia.UrlView.probeUnavailable", { error: probeError })}
        </p>
      )}
      <div className="flex justify-end gap-x-2">
        <Button size="XS" theme="blank" text={t("VirtualMedia.Common.cancel")} onClick={onCancel} />
        <Button
          size="XS"
          theme="primary"
          text={t("VirtualMedia.UrlView.useSource")}
          onClick={() => onUse(sources[choice].url)}
        />
      </div>
    </div>
  );
}

/** How a probed site bodes for mounting the image from it. */
type Verdict = "works" | "broken" | "unknown";

const VERDICT_CLASS: Record<Verdict, string> = {
  works: "font-medium text-green-600 dark:text-green-400",
  broken: "font-medium text-red-600 dark:text-red-400",
  unknown: "text-slate-400 dark:text-slate-500",
};

/** The last path segment: the image's file name. */
function fileName(url: string): string {
  const path = new URL(url).pathname;
  const name = path.slice(path.lastIndexOf("/") + 1);
  try {
    return decodeURIComponent(name) || url;
  } catch {
    return name;
  }
}

/** Text-sized; hidden if it fails to load, leaving just the name. */
function CatalogIcon({ src }: { src: string }) {
  const [failed, setFailed] = useState(false);
  if (failed) return null;
  return (
    <img
      src={src}
      alt=""
      className="h-[1em] w-[1em] shrink-0 object-contain"
      loading="lazy"
      onError={() => setFailed(true)}
    />
  );
}

function Status({ text }: { text: string }) {
  return <p className="text-xs text-slate-600 dark:text-slate-400">{text}</p>;
}
