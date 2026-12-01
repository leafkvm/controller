import { PlusCircleIcon } from "@heroicons/react/20/solid";
import { forwardRef, Fragment, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuDisc3, LuHardDrive, LuInfo, LuLink, LuRadioReceiver, LuX } from "react-icons/lu";

import { Button } from "@components/Button";
import Card, { GridCard } from "@components/Card";
import { formatters } from "@/utils";
import { PopoverHeader } from "@components/popovers/PopoverHeader";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { VirtualMediaMode } from "@/api/gen/storage_pb";
import { request } from "@/hooks/useKvmClient";
import { useLazyProperty, useProperty } from "@/hooks/useProperty";
import {
  driveStatus,
  fsLabel,
  modeLabel,
  requestEject,
  useHeldBusy,
} from "@/hooks/useVirtualMedia";
import { MediaName } from "@components/MediaName";
import { cx } from "@/tv";

/** Last path segment of a file-store path, for the "filename" line. */
function baseName(path: string | undefined): string {
  if (!path) return "";
  const parts = path.split("/");
  return parts[parts.length - 1] ?? "";
}

/** A URL's file name and host, for the name and source lines. */
function urlParts(url: string): { name: string; host: string } {
  try {
    const parsed = new URL(url);
    const name = decodeURIComponent(baseName(parsed.pathname));
    return { name: name || parsed.host, host: parsed.host };
  } catch {
    return { name: url, host: "" };
  }
}

function EjectIcon({ className }: { className?: string }) {
  return (
    <svg
      className={`${className} h-2.5 w-2.5 shrink-0`}
      viewBox="0 0 10 10"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
    >
      <path d="M4.99933 0.775635L0 5.77546H10L4.99933 0.775635Z" fill="currentColor" />
      <path d="M10 7.49976H0V9.22453H10V7.49976Z" fill="currentColor" />
    </svg>
  );
}

const MIB = 1024 * 1024;
const mib = (bytes: bigint | number) => (Number(bytes) / MIB).toFixed(1);
const mbPerSec = (bytesPerSec: number) => (bytesPerSec / 1e6).toFixed(1);
const clock = (unixMs: bigint) => new Date(Number(unixMs)).toLocaleTimeString();

/** Live transfer figures of the inserted medium: one line, or all of
 * them behind the info toggle. Mounted only while a medium is inserted, so
 * the 1 s poll of the lazy `virtual_media_stats` ends with it. `writable`:
 * a DISK_RW medium, which also shows what the target wrote. */
function MediaStatsBlock({ writable }: { writable: boolean }) {
  const { t } = useTranslation();
  const [details, setDetails] = useState(false);
  const stats = useLazyProperty("virtualMediaStats", 1000);
  if (!stats?.inserted) return null;

  const http = stats.http;
  const targetErrors = Number(stats.readErrors + stats.writeErrors);
  const errors = targetErrors + Number(http?.fetchErrors ?? 0n);
  const transfer = (rate: number, total: bigint) => `${mbPerSec(rate)} MB/s, ${mib(total)} MiB`;
  const rows: [string, string][] = [
    [t("VirtualMedia.MediaStats.read"), transfer(stats.readBytesPerSec, stats.readBytes)],
  ];
  if (writable) {
    rows.push(
      [t("VirtualMedia.MediaStats.written"), transfer(stats.writeBytesPerSec, stats.writeBytes)],
      [
        t("VirtualMedia.MediaStats.pendingWrites"),
        stats.dirty
          ? t("VirtualMedia.MediaStats.notFlushed")
          : t("VirtualMedia.MediaStats.flushed"),
      ],
    );
  }
  rows.push(
    [
      t("VirtualMedia.MediaStats.errors"),
      writable
        ? t("VirtualMedia.MediaStats.errorsValue", {
            reads: Number(stats.readErrors),
            writes: Number(stats.writeErrors),
          })
        : String(stats.readErrors),
    ],
    [t("VirtualMedia.MediaStats.since"), clock(stats.sinceUnixMs)],
  );
  if (http) {
    rows.push(
      [
        t("VirtualMedia.MediaStats.fromServer"),
        transfer(http.fetchedBytesPerSec, http.fetchedBytes),
      ],
      [
        t("VirtualMedia.MediaStats.requests"),
        t("VirtualMedia.MediaStats.requestsValue", {
          count: Number(http.fetches),
          inFlight: Number(http.fetchesInFlight),
          errors: Number(http.fetchErrors),
        }),
      ],
      [
        t("VirtualMedia.MediaStats.cache"),
        t("VirtualMedia.MediaStats.cacheValue", {
          used: mib(http.cacheUsedBytes),
          budget: mib(http.cacheBudgetBytes),
          runs: http.runs,
        }),
      ],
      [t("VirtualMedia.MediaStats.evictions"), String(http.evictions)],
      [
        t("VirtualMedia.MediaStats.roundTrip"),
        http.ttfbMedianMs === undefined ? "--" : `${http.ttfbMedianMs.toFixed(0)} ms`,
      ],
      [
        t("VirtualMedia.MediaStats.linkRate"),
        http.linkMbps === undefined ? "--" : `${http.linkMbps.toFixed(1)} Mbit/s`,
      ],
      [t("VirtualMedia.MediaStats.runCap"), `${mib(http.runCapBytes)} MiB`],
    );
  }

  return (
    <div className="pt-2 text-xs text-slate-600 dark:text-slate-400">
      <div className="flex items-center gap-x-1.5">
        <span className="tabular-nums">
          {t("VirtualMedia.MediaStats.summaryRead", {
            rate: mbPerSec(stats.readBytesPerSec),
            total: mib(stats.readBytes),
          })}
          {writable &&
            `, ${t("VirtualMedia.MediaStats.summaryWrite", {
              rate: mbPerSec(stats.writeBytesPerSec),
              total: mib(stats.writeBytes),
            })}`}
        </span>
        {errors > 0 && (
          <span
            className="rounded-sm bg-red-50 px-1 font-medium text-red-600 tabular-nums dark:bg-red-900/40 dark:text-red-400"
            title={http?.lastError}
          >
            {t("VirtualMedia.MediaStats.errorCount", { count: errors })}
          </span>
        )}
        <span className="ml-auto" title={t("VirtualMedia.MediaStats.toggleDetails")}>
          <Button
            size="XS"
            theme="blank"
            LeadingIcon={LuInfo}
            onClick={() => setDetails(d => !d)}
          />
        </span>
      </div>
      {details && (
        <>
          <dl className="mt-1 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5">
            {rows.map(([label, value]) => (
              <Fragment key={label}>
                <dt>{label}</dt>
                <dd className="font-medium text-slate-800 tabular-nums dark:text-slate-200">
                  {value}
                </dd>
              </Fragment>
            ))}
          </dl>
          {http?.lastError && (
            <p className="mt-1 break-words text-red-600 dark:text-red-400">
              {t("VirtualMedia.MediaStats.lastError", {
                time: clock(http.lastErrorUnixMs ?? 0n),
                error: http.lastError,
              })}
            </p>
          )}
        </>
      )}
    </div>
  );
}

const MountPopopover = forwardRef<HTMLDivElement, object>((_props, ref) => {
  const { t } = useTranslation();
  // Push property, broadcast on every drive change (insert, eject, the
  // target ejecting, busy flips): nothing here ever reads it back.
  const virtualMediaState = useProperty("virtualMediaState");
  const status = driveStatus(virtualMediaState);
  const loaded = status !== "empty" ? virtualMediaState : null;
  const busy = useHeldBusy(!!loaded?.inserted && !!loaded?.busy);
  const [pendingAction, setPendingAction] = useState<string | null>(null);

  const run = async (action: string, send: () => Promise<unknown>) => {
    setPendingAction(action);
    await send();
    setPendingAction(null);
  };

  // Empties the drive; for an image the target ejected, that is dismissing it.
  const handleEject = (action: "eject" | "dismiss") => run(action, requestEject);
  const handleInsert = () => run("insert", () => request({ case: "insertMedia", value: {} }));

  const renderStatus = () => {
    if (!loaded) return null;
    return (
      <div className="flex flex-wrap items-center gap-1.5 pt-2 text-xs font-medium">
        <span className="rounded-sm bg-slate-100 px-1.5 py-0.5 text-slate-700 dark:bg-slate-700 dark:text-slate-200">
          {modeLabel(t, loaded.mode)}
        </span>
        <span
          className={cx("rounded-sm px-1.5 py-0.5", {
            "bg-blue-50 text-blue-700 dark:bg-blue-900/40 dark:text-blue-300":
              status === "inserted",
            "bg-slate-100 text-slate-600 dark:bg-slate-700 dark:text-slate-300":
              status === "ejected",
          })}
        >
          {status === "inserted"
            ? t("VirtualMedia.MountPopover.inserted")
            : t("VirtualMedia.MountPopover.ejectedByTarget")}
        </span>
        {busy && (
          <span className="rounded-sm bg-amber-50 px-1.5 py-0.5 text-amber-700 dark:bg-amber-900/40 dark:text-amber-300">
            {t("VirtualMedia.MountPopover.inUse")}
          </span>
        )}
      </div>
    );
  };

  const renderGridCardContent = () => {
    if (!loaded) {
      return (
        <div className="space-y-1">
          {/* Adding a file is for mounting from the file store; without it
              only the network source is left. */}
          {ONBOARD_STORAGE_EMULATION_ENABLED && (
            <div className="inline-block">
              <Card>
                <div className="p-1">
                  <PlusCircleIcon className="h-4 w-4 shrink-0 text-blue-700 dark:text-white" />
                </div>
              </Card>
            </div>
          )}
          <div className="space-y-1">
            <h3 className="text-sm leading-none font-semibold text-black dark:text-white">
              {t("VirtualMedia.MountPopover.noMountedMedia")}
            </h3>
            {ONBOARD_STORAGE_EMULATION_ENABLED && (
              <p className="text-xs leading-none text-slate-700 dark:text-slate-300">
                {t("VirtualMedia.MountPopover.addFileToStart")}
              </p>
            )}
          </div>
        </div>
      );
    }

    const { source, size, mode, volumeLabel, fsType } = loaded;
    const http = source.case === "url";
    const { name, host } = http
      ? urlParts(source.value)
      : { name: baseName(source.value), host: "" };
    const origin = http ? host : t("VirtualMedia.MountPopover.deviceStorage");
    const Icon = mode === VirtualMediaMode.CDROM ? LuDisc3 : LuHardDrive;

    return (
      <div className="flex w-full items-start gap-x-3 text-left">
        <div className={cx("shrink-0", { "opacity-60": status === "ejected" })}>
          <Card>
            <div className="p-1.5">
              <Icon className="h-5 w-5 text-blue-700 dark:text-blue-500" />
            </div>
          </Card>
        </div>
        <div className="min-w-0 flex-1">
          <div className={cx({ "opacity-60": status === "ejected" })}>
            <h3
              className="flex min-w-0 items-baseline gap-x-2"
              title={[volumeLabel, http ? source.value : name].filter(Boolean).join("\n")}
            >
              <MediaName
                label={volumeLabel}
                name={formatters.truncateMiddle(name, 36)}
                size="base"
              />
            </h3>
            <p className="flex items-center gap-x-1 text-xs text-slate-600 dark:text-slate-400">
              {http && <LuLink className="h-3 w-3 shrink-0" />}
              <span className="truncate">
                {origin} · {formatters.bytes(Number(size))}
                {fsType && ` · ${fsLabel(t, fsType)}`}
              </span>
            </p>
          </div>
          {renderStatus()}
          {status === "inserted" && (
            <MediaStatsBlock writable={mode === VirtualMediaMode.DISK_RW} />
          )}
        </div>
      </div>
    );
  };

  const renderHint = () => {
    if (status !== "ejected") return null;
    return (
      <p className="text-xs text-slate-600 dark:text-slate-400">
        {t("VirtualMedia.MountPopover.ejectedByTargetHint")}
      </p>
    );
  };

  const { navigateTo } = useDeviceUiNavigation();

  return (
    <GridCard>
      <div className="space-y-4 p-4 py-3">
        <div ref={ref} className="grid h-full grid-cols-1 grid-rows-(--grid-headerBody)">
          <div className="h-full space-y-4">
            <div className="space-y-4">
              <PopoverHeader
                title={t("Virtual Media")}
                description={t("VirtualMedia.MountPopover.description")}
              />

              <div
                className="animate-fadeIn opacity-0 space-y-2"
                style={{
                  animationDuration: "0.7s",
                  animationDelay: "0.1s",
                }}
              >
                <div className="block select-none">
                  <div className="group">
                    <Card>
                      {loaded ? (
                        <div className="w-full p-4">{renderGridCardContent()}</div>
                      ) : (
                        <div className="w-full px-4 py-8">
                          <div className="flex h-full flex-col items-center justify-center text-center">
                            {renderGridCardContent()}
                          </div>
                        </div>
                      )}
                    </Card>
                  </div>
                </div>
                {renderHint()}
                {status === "inserted" && (
                  <div className="flex items-center justify-end gap-2 text-xs select-none">
                    <Button
                      size="SM"
                      theme="primary"
                      text={t("VirtualMedia.MountPopover.eject")}
                      LeadingIcon={EjectIcon}
                      loading={pendingAction === "eject"}
                      disabled={pendingAction !== null}
                      onClick={() => handleEject("eject")}
                    />
                  </div>
                )}
                {status === "ejected" && (
                  <div className="flex items-center justify-end gap-2 text-xs select-none">
                    <Button
                      size="SM"
                      theme="light"
                      text={t("VirtualMedia.MountPopover.dismiss")}
                      LeadingIcon={LuX}
                      loading={pendingAction === "dismiss"}
                      disabled={pendingAction !== null}
                      onClick={() => handleEject("dismiss")}
                    />
                    <Button
                      size="SM"
                      theme="primary"
                      text={t("VirtualMedia.MountPopover.insertAgain")}
                      LeadingIcon={LuDisc3}
                      loading={pendingAction === "insert"}
                      disabled={pendingAction !== null}
                      onClick={() => handleInsert()}
                    />
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>

        {status === "empty" && (
          <div
            className="flex animate-fadeIn items-center justify-end gap-x-2 opacity-0"
            style={{
              animationDuration: "0.7s",
              animationDelay: "0.2s",
            }}
          >
            <span className="text-sm text-slate-700 select-none dark:text-slate-300">
              {t("VirtualMedia.MountPopover.mountFrom")}
            </span>
            <Button
              size="SM"
              theme="light"
              text={t("VirtualMedia.MountPopover.network")}
              onClick={() => navigateTo("/mount/url")}
              LeadingIcon={LuLink}
            />
            {ONBOARD_STORAGE_EMULATION_ENABLED && (
              <Button
                size="SM"
                theme="light"
                text={t("VirtualMedia.MountPopover.storage")}
                onClick={() => navigateTo("/mount/storage")}
                LeadingIcon={LuRadioReceiver}
              />
            )}
          </div>
        )}
      </div>
    </GridCard>
  );
});

MountPopopover.displayName = "MountSidebarRoute";

export default MountPopopover;
