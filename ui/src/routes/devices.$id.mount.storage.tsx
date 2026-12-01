// "Mount from Internal Storage" (/mount/storage): mounting images from the
// device's own file store, uploading them, having the device download them
// (start_url_download) and creating blank disks. Only
// builds with ONBOARD_STORAGE_EMULATION (vite.config.ts) have this route;
// the others leave it out of the bundle.
//
// Virtual-media image library. The old JSON-RPC image store
// (listStorageFiles / getStorageSpace / deleteStorageFile / the
// /storage/tus upload endpoint) is gone: images are ordinary files under
// the file store's `media/` directory (files.proto) and the free-space
// figure is `Property.file_store_space`. Uploads take the store's HTTP
// transfer plane, which is the same session `begin_file_upload` opens, so
// an interrupted upload resumes by simply picking the same file again.

import { useCallback, useEffect, useEffectEvent, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  LuCheck,
  LuCloudDownload,
  LuDisc3,
  LuDownload,
  LuFile,
  LuFilePlus,
  LuHardDrive,
  LuUpload,
  LuX,
} from "react-icons/lu";
import { ExclamationCircleIcon, PlusCircleIcon } from "@heroicons/react/20/solid";
import { TrashIcon } from "@heroicons/react/16/solid";
import { useLocation, useNavigate } from "react-router";

import Card from "@/components/Card";
import { Button } from "@components/Button";
import { formatters } from "@/utils";
import Fieldset from "@/components/Fieldset";
import TransferProgress from "@/components/TransferProgress";
import { InputFieldWithLabel } from "@/components/InputField";
import { deleteFile, downloadUrl, httpUpload, listFiles } from "@/api/files";
import { FileKind, type FileEntry, type UrlDownload } from "@/api/gen/files_pb";
import { VirtualMediaMode } from "@/api/gen/storage_pb";
import { errorText } from "@/api/errors";
import {
  getSession,
  reportFailure,
  request,
  useKvmAccess,
  type RequestOptions,
} from "@/hooks/useKvmClient";
import { useSessionData } from "@/hooks/useSessionData";
import { defaultModeFor, fsLabel, isHttpUrl, modeLabel } from "@/hooks/useVirtualMedia";
import { MediaName } from "@components/MediaName";
import { useProperty } from "@/hooks/useProperty";
import { useKvmClientContext } from "@/providers/KvmClientContext";

import notifications from "../notifications";
import { cx } from "@/tv";

import { MountDialog, UrlImageForm, UsbModeSelector, ViewHeader } from "./devices.$id.mount";

/** Where virtual-media images live in the file store. */
const MEDIA_DIR = "media";

/** One PATCH body. The HTTP plane streams to disk, so this only bounds
 * how much of the file is buffered in the browser at a time. */
const UPLOAD_SLICE = 20 * 1024 * 1024;

interface StorageFile {
  /** Name within `media/`; `media/<name>` is the store path. */
  name: string;
  /** Bytes on disk — committed bytes for an interrupted upload. */
  size: number;
  modifiedAtMs: number;
  /** A FILE_KIND_PARTIAL_UPLOAD entry: an upload that never finished. */
  incomplete: boolean;
  /** Incomplete only: the size it will have. */
  expectedSize: number;
  /** Incomplete only: the URL the device was downloading it from, when
   * it was a download rather than an upload. */
  downloadUrl: string | null;
  /** What the server's content sniff found (`FileEntry.summary`): an
   * ISO9660 disc, an MBR-partitioned disk, or neither. Picks which mount
   * modes are offered. */
  content: "iso" | "disk" | "unknown";
  /** `ImageSummary.fs_type`: "iso9660" or "udf", a disk's filesystem, "unformatted"
   * or "unknown"; null when `content` is "unknown". */
  fsType: string | null;
  /** Disk only: last mounted read-write (`ImageSummary.last_mounted_rw`). */
  lastMountedRw: boolean;
  /** Volume label, for the row. */
  label: string | null;
}

function contentOf(
  summary: FileEntry["summary"],
): Pick<StorageFile, "content" | "fsType" | "label" | "lastMountedRw"> {
  if (summary.case !== "image") {
    return { content: "unknown", fsType: null, label: null, lastMountedRw: false };
  }
  const { fsType, label, lastMountedRw } = summary.value;
  return {
    // The disc/disk decision is the filesystem's.
    content: fsType === "iso9660" || fsType === "udf" ? "iso" : "disk",
    fsType,
    label: label || null,
    lastMountedRw,
  };
}

/** The mode a file gets when picked: a disc is a CD; a partitioned
 * disk comes back the way it was last mounted (write-protected if never);
 * anything else goes by its extension. The drive's own image keeps its
 * current mode where that mode is offered. */
function modeOnSelect(
  file: StorageFile,
  driveMode: VirtualMediaMode | null,
): VirtualMediaMode | null {
  if (file.content === "iso") {
    return driveMode === VirtualMediaMode.DISK_RO ? driveMode : VirtualMediaMode.CDROM;
  }
  if (file.content === "disk") {
    const rw = driveMode !== null ? driveMode === VirtualMediaMode.DISK_RW : file.lastMountedRw;
    return rw ? VirtualMediaMode.DISK_RW : VirtualMediaMode.DISK_RO;
  }
  return driveMode ?? defaultModeFor(file.name);
}

/** Starts (or resumes) a device-side download into media/. Resolves to
 * the error text when it failed. */
async function startDownload(
  url: string,
  name: string,
  options?: RequestOptions,
): Promise<string | null> {
  const outcome = await request(
    { case: "startUrlDownload", value: { url, path: `${MEDIA_DIR}/${name}`, overwrite: false } },
    options,
  );
  return outcome.ok ? null : outcome.error;
}

async function cancelDownload(keepPartial: boolean) {
  await request({ case: "cancelUrlDownload", value: { keepPartial } });
}

export default function MountStorageRoute() {
  const { t } = useTranslation();
  const { canAdmin } = useKvmAccess();
  const navigate = useNavigate();
  // "Mount from URL" sends its URL here to download it.
  const downloadUrl = (useLocation().state as { downloadUrl?: string } | null)?.downloadUrl;
  const [view, setView] = useState<"list" | "upload" | "create" | "download">(
    downloadUrl !== undefined && canAdmin ? "download" : "list",
  );
  const [error, setError] = useState<string | null>(null);

  const [resumeFileName, setResumeFileName] = useState<string | null>(null);
  // A file dropped on the list or picked with its upload button, uploaded
  // as soon as the upload view opens.
  const [droppedFile, setDroppedFile] = useState<File | null>(null);
  const [mountInProgress, setMountInProgress] = useState(false);
  // A freshly created blank disk, selected as DISK_RW on return to the list.
  const [preselect, setPreselect] = useState<string | null>(null);

  // Re-broadcast on a server cadence and after every mutation.
  const storageSpace = useProperty("fileStoreSpace");
  // Any store mutation — ours, another client's, or a shell dropping an
  // image into media/ — re-lists. Replaces every post-write refresh call.
  const { data: storageFiles = [] } = useSessionData(
    MEDIA_DIR,
    async session =>
      (await listFiles(session, MEDIA_DIR))
        .filter(entry => entry.kind === FileKind.REGULAR || entry.kind === FileKind.PARTIAL_UPLOAD)
        .map((entry): StorageFile => ({
          name: entry.name,
          size: Number(entry.size),
          // NB `modified_at_unix_ms` is an mtime; the old column showed
          // a creation time. Same column, slightly different meaning.
          modifiedAtMs: Number(entry.modifiedAtUnixMs),
          incomplete: entry.kind === FileKind.PARTIAL_UPLOAD,
          expectedSize: Number(entry.expectedSize),
          downloadUrl: entry.downloadUrl ?? null,
          ...contentOf(entry.summary),
        })),
    {
      refreshOn: "filesChanged",
      onError: reportFailure,
    },
  );

  // The device's one download. One transfer at a time: uploads wait while
  // it runs (a failed one no longer counts).
  const download = useProperty("urlDownloadState")?.download ?? null;
  const downloading = download !== null && !download.error;
  const bytesFree = storageSpace ? Number(storageSpace.bytesFree) : null;

  /** Why `file` can't be uploaded: it doesn't fit. A partial of the same
   * file already holds its space (begin_file_upload preallocates). */
  function spaceProblem(file: File): string | null {
    if (bytesFree === null || file.size <= bytesFree) return null;
    const resumable = storageFiles.some(
      f => f.incomplete && f.name === file.name && f.expectedSize === file.size,
    );
    return resumable
      ? null
      : t("VirtualMedia.UploadFileView.notEnoughSpace", {
          size: formatters.bytes(file.size),
          free: formatters.bytes(bytesFree),
        });
  }

  async function handleStorageMount(fileName: string, mode: VirtualMediaMode) {
    setMountInProgress(true);
    // A failed mount takes over the dialog (MountDialog's error view).
    const outcome = await request(
      { case: "mountStorageMedia", value: { path: `${MEDIA_DIR}/${fileName}`, mode } },
      { quiet: true },
    );
    setMountInProgress(false);
    if (!outcome.ok) {
      setError(outcome.error);
      return;
    }
    navigate("..");
  }

  return (
    <MountDialog error={error} onRetry={() => setError(null)} wide={view === "list"}>
      {view === "list" && (
        <DeviceFileView
          mountInProgress={mountInProgress}
          onMountStorageFile={(name, mode) => void handleStorageMount(name, mode)}
          onUploadFile={
            canAdmin && !downloading
              ? (file, resuming) => {
                  const problem = spaceProblem(file);
                  if (problem) {
                    notifications.error(problem);
                    return;
                  }
                  setResumeFileName(resuming ? file.name : null);
                  setDroppedFile(file);
                  setView("upload");
                }
              : null
          }
          onCreateDiskClick={() => setView("create")}
          onDownloadClick={canAdmin && !downloading ? () => setView("download") : null}
          download={download}
          preselect={preselect}
          storageFiles={storageFiles}
          bytesUsed={storageSpace ? Number(storageSpace.bytesUsed) : null}
          bytesFree={bytesFree}
        />
      )}
      {view === "upload" && canAdmin && (
        <UploadFileView
          onBack={() => setView("list")}
          onCancelUpload={() => setView("list")}
          resumeFileName={resumeFileName ?? undefined}
          droppedFile={droppedFile}
          spaceProblem={spaceProblem}
        />
      )}
      {view === "download" && canAdmin && (
        <DownloadView
          initialUrl={downloadUrl ?? ""}
          existingNames={storageFiles.filter(file => !file.incomplete).map(file => file.name)}
          onBack={() => setView("list")}
        />
      )}
      {view === "create" && canAdmin && (
        <CreateDiskView
          existingNames={storageFiles.map(file => file.name)}
          bytesFree={bytesFree}
          onBack={() => setView("list")}
          onCreated={name => {
            setPreselect(name);
            setView("list");
          }}
        />
      )}
    </MountDialog>
  );
}

/** Share of the store in use, as a ring filled clockwise from the top. */
function StorageRing({ percent }: { percent: number }) {
  const radius = 7;
  const circumference = 2 * Math.PI * radius;
  return (
    <svg viewBox="0 0 20 20" className="h-5 w-5 shrink-0 -rotate-90" aria-hidden>
      <circle
        cx="10"
        cy="10"
        r={radius}
        fill="none"
        strokeWidth="3"
        className="stroke-slate-200 dark:stroke-slate-700"
      />
      <circle
        cx="10"
        cy="10"
        r={radius}
        fill="none"
        strokeWidth="3"
        strokeDasharray={circumference}
        strokeDashoffset={circumference * (1 - Math.min(percent, 100) / 100)}
        className="stroke-blue-700 transition-[stroke-dashoffset] duration-300 dark:stroke-blue-500"
      />
    </svg>
  );
}

/** Top of `el` in the viewport, from layout offsets: unlike
 * getBoundingClientRect it ignores the transforms of the modal's enter
 * transition and the fade-ins, so the first measurement is already right. */
function layoutTop(el: HTMLElement): number {
  let top = 0;
  for (let node: HTMLElement | null = el; node; node = node.offsetParent as HTMLElement | null) {
    top += node.offsetTop;
  }
  return top;
}

/** Room the modal keeps below the dialog (Modal: p-4, md:my-8). */
const MODAL_BOTTOM_GAP = { base: 16, md: 48 };
const MIN_LIST_HEIGHT = 160;

/**
 * Max height for the scrolling list inside the mount dialog, so the whole
 * dialog (`[data-dialog-panel]`) fits the window. A shorter list keeps its
 * natural height. Remeasured when the window or the dialog changes size;
 * `shown` says whether the list is rendered at all.
 */
function useFitToViewport(listRef: React.RefObject<HTMLDivElement | null>, shown: boolean) {
  const [maxHeight, setMaxHeight] = useState<number | undefined>(undefined);
  useEffect(() => {
    const list = listRef.current;
    const panel = list?.closest<HTMLElement>("[data-dialog-panel]");
    if (!list || !panel) return;
    const measure = () => {
      const below = layoutTop(panel) + panel.offsetHeight - (layoutTop(list) + list.offsetHeight);
      const gap = window.matchMedia("(min-width: 768px)").matches
        ? MODAL_BOTTOM_GAP.md
        : MODAL_BOTTOM_GAP.base;
      const available = window.innerHeight - gap - layoutTop(list) - below;
      setMaxHeight(Math.max(MIN_LIST_HEIGHT, Math.floor(available)));
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(panel);
    window.addEventListener("resize", measure);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [listRef, shown]);
  return maxHeight;
}

/** Whether a drag carries files (rather than text or a link). */
function hasFiles(e: React.DragEvent | DragEvent): boolean {
  return !!e.dataTransfer?.types.includes("Files");
}

/**
 * Makes an element a drop target for one file: spread `handlers` on it;
 * `dragging` is set while files are dragged over it; a null `onFile`
 * turns the target off. While the component is mounted, a file dropped
 * anywhere else on the page is ignored rather than opened by the
 * browser, which would leave the KVM page.
 */
function useFileDrop(onFile: ((file: File) => void) | null) {
  const [dragging, setDragging] = useState(false);
  // dragenter/dragleave also fire for every child crossed.
  const depth = useRef(0);
  const enabled = onFile !== null;

  useEffect(() => {
    const ignore = (e: DragEvent) => {
      if (hasFiles(e)) e.preventDefault();
    };
    window.addEventListener("dragover", ignore);
    window.addEventListener("drop", ignore);
    return () => {
      window.removeEventListener("dragover", ignore);
      window.removeEventListener("drop", ignore);
    };
  }, []);

  const handlers = onFile
    ? {
        onDragEnter: (e: React.DragEvent) => {
          if (!hasFiles(e)) return;
          depth.current += 1;
          setDragging(true);
        },
        onDragOver: (e: React.DragEvent) => {
          if (!hasFiles(e)) return;
          e.preventDefault();
          e.dataTransfer.dropEffect = "copy";
        },
        onDragLeave: (e: React.DragEvent) => {
          if (!hasFiles(e)) return;
          depth.current = Math.max(0, depth.current - 1);
          if (depth.current === 0) setDragging(false);
        },
        onDrop: (e: React.DragEvent) => {
          if (!hasFiles(e)) return;
          e.preventDefault();
          depth.current = 0;
          setDragging(false);
          // The first plain file; a dropped folder is skipped.
          for (const item of e.dataTransfer.items) {
            if (item.kind !== "file" || item.webkitGetAsEntry()?.isFile === false) continue;
            const file = item.getAsFile();
            if (file) {
              onFile(file);
              return;
            }
          }
        },
      }
    : {};
  return { dragging: enabled && dragging, handlers };
}

function DeviceFileView({
  onMountStorageFile,
  mountInProgress,
  onCreateDiskClick,
  onDownloadClick,
  download,
  onUploadFile,
  preselect,
  storageFiles,
  bytesUsed,
  bytesFree,
}: {
  onMountStorageFile: (name: string, mode: VirtualMediaMode) => void;
  mountInProgress: boolean;
  onCreateDiskClick: () => void;
  /** Opens the download view; null when a download can't start now. */
  onDownloadClick: (() => void) | null;
  /** The device's download (`url_download_state`), shown above the list. */
  download: UrlDownload | null;
  /** Uploads a file dropped on the view or picked with the upload button,
   * or `resuming` an interrupted upload (picked by its "continue" button);
   * null when uploads aren't allowed, or wait for a download. */
  onUploadFile: ((file: File, resuming: boolean) => void) | null;
  preselect: string | null;
  storageFiles: StorageFile[];
  bytesUsed: number | null;
  bytesFree: number | null;
}) {
  const { t } = useTranslation();
  const { canAdmin } = useKvmAccess();
  const { baseUrl } = useKvmClientContext();

  const [selected, setSelected] = useState<string | null>(preselect);
  const [usbMode, setUsbMode] = useState<VirtualMediaMode>(
    preselect !== null ? VirtualMediaMode.DISK_RW : VirtualMediaMode.CDROM,
  );

  // The image in the drive, if it comes from this directory: while
  // inserted it cannot be deleted (nor downloaded as DISK_RW).
  const drive = useProperty("virtualMediaState");
  const driveName =
    drive?.source.case === "path" && drive.source.value.startsWith(`${MEDIA_DIR}/`)
      ? drive.source.value.slice(MEDIA_DIR.length + 1)
      : null;
  const driveIsRwDisk = drive?.mode === VirtualMediaMode.DISK_RW;
  const listRef = useRef<HTMLDivElement>(null);
  const listMaxHeight = useFitToViewport(listRef, storageFiles.length > 0);
  const { dragging, handlers: dropHandlers } = useFileDrop(
    onUploadFile && (file => onUploadFile(file, false)),
  );
  const pickerRef = useRef<HTMLInputElement>(null);
  // The interrupted upload the picker was opened to continue, if any:
  // only the same file name can continue it.
  const resumeRef = useRef<string | null>(null);
  const pickFile = (resume: string | null) => {
    if (!onUploadFile) return;
    resumeRef.current = resume;
    pickerRef.current?.click();
  };

  const percentageUsed = useMemo(() => {
    if (bytesUsed === null || bytesFree === null) return 0;
    const total = bytesUsed + bytesFree;
    if (total <= 0) return 0;
    return Number(((bytesUsed / total) * 100).toFixed(1));
  }, [bytesUsed, bytesFree]);

  async function handleDeleteFile(file: StorageFile) {
    const session = getSession();
    if (!session) return;
    try {
      // A partial upload is a separate entry kind and needs the flag;
      // this replaces the old ".incomplete" filename convention.
      await deleteFile(session, `${MEDIA_DIR}/${file.name}`, { partialUpload: file.incomplete });
    } catch (e) {
      reportFailure(e);
      return;
    }
    // `Event.files_changed` re-lists.
  }

  function handleOnSelectFile(file: StorageFile) {
    setSelected(file.name);
    const mode = modeOnSelect(file, file.name === driveName && drive ? drive.mode : null);
    if (mode !== null) setUsbMode(mode);
  }

  const selectedContent = storageFiles.find(file => file.name === selected)?.content ?? "unknown";
  const downloading = download !== null && !download.error;
  // The partial the running download writes.
  const downloadingName =
    downloading && download.path.startsWith(`${MEDIA_DIR}/`)
      ? download.path.slice(MEDIA_DIR.length + 1)
      : null;

  return (
    <div className="relative w-full space-y-4" {...dropHandlers}>
      {dragging && (
        <div className="pointer-events-none absolute -inset-4 z-20 flex flex-col items-center justify-center gap-y-2 rounded-md border-2 border-dashed border-blue-500 bg-white/90 text-center dark:bg-slate-900/90">
          <LuUpload className="h-6 w-6 text-blue-700 dark:text-blue-500" />
          <p className="text-sm font-semibold text-black dark:text-white">
            {t("VirtualMedia.DeviceFileView.dropToUpload")}
          </p>
        </div>
      )}
      <ViewHeader
        title={t("VirtualMedia.DeviceFileView.title")}
        description={t("VirtualMedia.DeviceFileView.description")}
      />

      {download && <DownloadPanel download={download} />}

      <div
        className="w-full animate-fadeIn opacity-0"
        style={{
          animationDuration: "0.7s",
          animationDelay: "0.1s",
        }}
      >
        <Card>
          {storageFiles.length === 0 ? (
            <div
              className={cx("flex items-center justify-center py-8 text-center", {
                "cursor-pointer hover:bg-blue-50/50 dark:hover:bg-blue-900/50": onUploadFile,
              })}
              onClick={() => pickFile(null)}
            >
              <div className="space-y-1">
                <PlusCircleIcon className="mx-auto h-6 w-6 text-blue-700 dark:text-blue-500" />
                <h3 className="text-sm leading-none font-semibold text-black dark:text-white">
                  {t("VirtualMedia.DeviceFileView.noImagesAvailable")}
                </h3>
                <p className="text-xs leading-none text-slate-700 dark:text-slate-300">
                  {onUploadFile
                    ? t("VirtualMedia.DeviceFileView.dropOrClickPrompt")
                    : t("VirtualMedia.DeviceFileView.uploadPrompt")}
                </p>
              </div>
            </div>
          ) : (
            <div
              ref={listRef}
              className="visible-scrollbar w-full divide-y divide-slate-800/20 overflow-y-auto overscroll-none bg-white dark:divide-slate-300/20 dark:bg-slate-800"
              style={{ maxHeight: listMaxHeight }}
            >
              {onUploadFile && (
                // The list's first row, about 60% of an image row's height.
                <div className="flex items-center justify-center gap-x-1.5 py-2 text-xs leading-4 text-slate-500 select-none dark:text-slate-400">
                  <LuUpload aria-hidden className="h-3 w-3 shrink-0" />
                  {t("VirtualMedia.DeviceFileView.dropHint")}
                </div>
              )}
              {storageFiles.map(file => {
                const inDrive = !file.incomplete && file.name === driveName;
                const inserted = inDrive && !!drive?.inserted;
                const beingDownloaded = file.incomplete && file.name === downloadingName;
                const sourceUrl = file.downloadUrl;
                return (
                  <PreUploadedImageItem
                    key={`${file.name}:${file.incomplete}`}
                    name={file.name}
                    content={file.content}
                    driveBadge={
                      inDrive && drive
                        ? `${modeLabel(t, drive.mode)} · ${
                            inserted
                              ? t("VirtualMedia.DeviceFileView.inDrive")
                              : t("VirtualMedia.DeviceFileView.inDriveEjected")
                          }`
                        : null
                    }
                    deleteBlocked={inserted || beingDownloaded}
                    downloadHref={
                      file.incomplete || (inserted && driveIsRwDisk)
                        ? null
                        : downloadUrl(baseUrl, `${MEDIA_DIR}/${file.name}`)
                    }
                    downloadBlocked={inserted && driveIsRwDisk}
                    size={formatters.bytes(file.size)}
                    uploadedAt={formatters.date(new Date(file.modifiedAtMs), { month: "short" })}
                    label={file.label}
                    fsText={file.fsType ? fsLabel(t, file.fsType) : null}
                    incomplete={
                      !file.incomplete
                        ? null
                        : beingDownloaded
                          ? { status: t("VirtualMedia.DeviceFileView.downloading") }
                          : sourceUrl !== null
                            ? {
                                status: t("VirtualMedia.DeviceFileView.downloadInterrupted"),
                                tooltip: t(
                                  "VirtualMedia.DeviceFileView.downloadInterruptedTooltip",
                                  {
                                    url: sourceUrl,
                                  },
                                ),
                                action: t("VirtualMedia.DeviceFileView.resumeDownload"),
                                onAction:
                                  canAdmin && !downloading
                                    ? () => void startDownload(sourceUrl, file.name)
                                    : null,
                              }
                            : {
                                status: t("VirtualMedia.DeviceFileView.uploadInterrupted"),
                                tooltip: t("VirtualMedia.DeviceFileView.uploadInterruptedTooltip"),
                                action: t("VirtualMedia.DeviceFileView.continueUpload"),
                                onAction: onUploadFile && (() => pickFile(file.name)),
                              }
                    }
                    isSelected={selected === file.name && !file.incomplete}
                    onDelete={() => {
                      const deleteLabel = file.incomplete
                        ? `${file.name} (${
                            sourceUrl !== null
                              ? t("VirtualMedia.DeviceFileView.downloadInterrupted")
                              : t("VirtualMedia.DeviceFileView.uploadInterrupted")
                          })`
                        : file.name;
                      if (
                        window.confirm(
                          t("VirtualMedia.DeviceFileView.deleteConfirmation", {
                            filename: deleteLabel,
                          }),
                        )
                      ) {
                        void handleDeleteFile(file);
                      }
                    }}
                    onSelect={() => handleOnSelectFile(file)}
                  />
                );
              })}
            </div>
          )}
          <div className="flex items-center justify-between gap-x-3 border-t border-slate-800/20 px-3 py-2 dark:border-slate-300/20">
            <div className="flex items-center gap-x-2 text-xs text-slate-700 select-none dark:text-slate-300">
              <StorageRing percent={percentageUsed} />
              <span>
                {t("VirtualMedia.DeviceFileView.storageUsage", {
                  free: formatters.bytes(bytesFree ?? 0),
                  total: formatters.bytes((bytesUsed ?? 0) + (bytesFree ?? 0)),
                })}
              </span>
            </div>
            <div className="flex items-center gap-x-1">
              <span title={t("VirtualMedia.DeviceFileView.createBlankDisk")}>
                <Button
                  size="XS"
                  theme="blank"
                  disabled={!canAdmin}
                  LeadingIcon={LuFilePlus}
                  onClick={() => onCreateDiskClick()}
                />
              </span>
              <span
                title={
                  canAdmin && downloading
                    ? t("VirtualMedia.DeviceFileView.downloadRunning")
                    : t("VirtualMedia.DeviceFileView.downloadFromUrl")
                }
              >
                <Button
                  size="XS"
                  theme="blank"
                  disabled={!onDownloadClick}
                  LeadingIcon={LuCloudDownload}
                  onClick={() => onDownloadClick?.()}
                />
              </span>
              <span
                title={
                  canAdmin && downloading
                    ? t("VirtualMedia.DeviceFileView.uploadWaitsForDownload")
                    : t("VirtualMedia.DeviceFileView.uploadNewImage")
                }
              >
                <Button
                  size="XS"
                  theme="blank"
                  disabled={!onUploadFile}
                  LeadingIcon={LuUpload}
                  onClick={() => pickFile(null)}
                />
              </span>
              <input
                ref={pickerRef}
                type="file"
                className="hidden"
                accept=".iso, .img"
                onChange={e => {
                  const file = e.target.files?.[0];
                  // Cleared so picking the same file again still fires.
                  e.target.value = "";
                  const resume = resumeRef.current;
                  resumeRef.current = null;
                  if (!file) return;
                  if (resume !== null && file.name !== resume) {
                    notifications.error(
                      t("VirtualMedia.UploadFileView.wrongResumeFile", { filename: resume }),
                    );
                    return;
                  }
                  onUploadFile?.(file, resume !== null);
                }}
              />
            </div>
          </div>
        </Card>
      </div>

      {storageFiles.length > 0 && (
        <div
          className="flex animate-fadeIn items-end justify-between opacity-0"
          style={{
            animationDuration: "0.7s",
            animationDelay: "0.15s",
          }}
        >
          {selected !== null && (
            <Fieldset>
              {selectedContent === "iso" ? (
                // A disc image: a CD, or the same bytes as a write-protected disk.
                <UsbModeSelector usbMode={usbMode} setUsbMode={setUsbMode} allowReadWrite={false} />
              ) : selectedContent === "disk" ? (
                <AllowWritesToggle
                  checked={usbMode === VirtualMediaMode.DISK_RW}
                  onChange={writable =>
                    setUsbMode(writable ? VirtualMediaMode.DISK_RW : VirtualMediaMode.DISK_RO)
                  }
                />
              ) : (
                <UsbModeSelector usbMode={usbMode} setUsbMode={setUsbMode} allowReadWrite />
              )}
            </Fieldset>
          )}
          <div className="ml-auto">
            <Button
              size="MD"
              disabled={selected === null || mountInProgress}
              theme="primary"
              text={t("VirtualMedia.DeviceFileView.mountFile")}
              loading={mountInProgress}
              onClick={() => {
                if (selected === null) return;
                onMountStorageFile(selected, usbMode);
              }}
            />
          </div>
        </div>
      )}
    </div>
  );
}

function UploadFileView({
  onBack,
  onCancelUpload,
  resumeFileName,
  droppedFile,
  spaceProblem,
}: {
  onBack: () => void;
  onCancelUpload: () => void;
  /** Why a file can't be uploaded for lack of space, if it can't. */
  spaceProblem: (file: File) => string | null;
  /** Uploaded right away when the view opens. */
  droppedFile: File | null;
  /** Set when continuing an interrupted upload: the user must pick the
   * same file, and `begin_file_upload` hands back the resume point. */
  resumeFileName?: string;
}) {
  const { t } = useTranslation();
  const { baseUrl, token } = useKvmClientContext();
  const [uploadState, setUploadState] = useState<"idle" | "uploading" | "success">("idle");
  const [uploadProgress, setUploadProgress] = useState(0);
  const [uploadedFileName, setUploadedFileName] = useState<string | null>(null);
  const [uploadedFileSize, setUploadedFileSize] = useState<number | null>(null);
  const [uploadSpeed, setUploadSpeed] = useState<number | null>(null);
  const [fileError, setFileError] = useState<string | null>(null);
  const [uploadError, setUploadError] = useState<string | null>(null);

  const speedHistoryRef = useRef<number[]>([]);
  const lastUploadedBytesRef = useRef(0);
  // Set when an upload starts.
  const lastUpdateTimeRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  // Leaving the view pauses the transfer; the server keeps what arrived
  // and picking the same file again resumes from the committed offset.
  useEffect(() => {
    return () => abortRef.current?.abort();
  }, []);

  const handleCancelUpload = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    onCancelUpload();
    setUploadState("idle");
    setUploadProgress(0);
    setUploadedFileName(null);
    setUploadedFileSize(null);
    setUploadSpeed(null);
  }, [onCancelUpload]);

  const startUpload = (file: File) => {
    setUploadError(null);

    if (resumeFileName && file.name !== resumeFileName) {
      setFileError(t("VirtualMedia.UploadFileView.wrongResumeFile", { filename: resumeFileName }));
      return;
    }
    const problem = spaceProblem(file);
    if (problem) {
      setFileError(problem);
      return;
    }

    setFileError(null);
    setUploadedFileName(file.name);
    setUploadedFileSize(file.size);
    setUploadState("uploading");

    speedHistoryRef.current = [];
    lastUploadedBytesRef.current = 0;
    lastUpdateTimeRef.current = Date.now();

    const session = getSession();
    if (!session) {
      setUploadError("not connected");
      setUploadState("idle");
      return;
    }

    const controller = new AbortController();
    abortRef.current = controller;

    void (async () => {
      try {
        const result = await httpUpload(
          baseUrl,
          token,
          session,
          file,
          `${MEDIA_DIR}/${file.name}`,
          UPLOAD_SLICE,
          // Replaces a completed image of the same name; a partial at the
          // same path with the same size is resumed either way.
          true,
          (bytesSent, bytesTotal) => {
            const now = Date.now();
            const timeDiff = (now - lastUpdateTimeRef.current) / 1000;
            const bytesDiff = bytesSent - lastUploadedBytesRef.current;

            if (timeDiff > 0) {
              speedHistoryRef.current.push(bytesDiff / timeDiff);
              if (speedHistoryRef.current.length > 5) speedHistoryRef.current.shift();
              setUploadSpeed(
                speedHistoryRef.current.reduce((a, b) => a + b, 0) / speedHistoryRef.current.length,
              );
            }

            lastUploadedBytesRef.current = bytesSent;
            lastUpdateTimeRef.current = now;
            setUploadProgress(bytesTotal > 0 ? (bytesSent / bytesTotal) * 100 : 0);
          },
          controller.signal,
        );
        // A paused transfer resolves with done: false rather than throwing.
        if (result.done) setUploadState("success");
      } catch (e) {
        console.error("Upload error:", e);
        setUploadError(errorText(e));
        setUploadState("idle");
      } finally {
        if (abortRef.current === controller) abortRef.current = null;
      }
    })();
  };

  const handleFileChange = (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (file) startUpload(file);
  };

  const startDropped = useEffectEvent((file: File) => startUpload(file));
  useEffect(() => {
    // Starts a transfer, whose progress is what the state tracks.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    if (droppedFile) startDropped(droppedFile);
  }, [droppedFile]);

  const { dragging, handlers: dropHandlers } = useFileDrop(
    uploadState === "uploading" ? null : startUpload,
  );

  return (
    <div className="w-full space-y-4">
      <ViewHeader
        title={t("VirtualMedia.UploadFileView.title")}
        description={
          resumeFileName
            ? t("VirtualMedia.UploadFileView.continueUploadDescription", {
                filename: resumeFileName,
              })
            : t("VirtualMedia.UploadFileView.description")
        }
      />
      <div
        className="animate-fadeIn space-y-2 opacity-0"
        style={{
          animationDuration: "0.7s",
        }}
      >
        <div
          onClick={() => {
            if (uploadState === "idle") {
              document.getElementById("file-upload")?.click();
            }
          }}
          className="block select-none"
          {...dropHandlers}
        >
          <div className="group">
            <Card
              className={cx("transition-all duration-300", {
                "cursor-pointer hover:bg-blue-50/50 dark:hover:bg-blue-900/50":
                  uploadState === "idle",
                "bg-blue-50/50 ring-2 ring-blue-500 dark:bg-blue-900/50": dragging,
              })}
            >
              <div className="h-[11.625rem] w-full px-4">
                <div className="flex h-full flex-col items-center justify-center text-center">
                  {uploadState === "idle" && (
                    <div className="space-y-1">
                      <div className="inline-block">
                        <Card>
                          <div className="p-1">
                            <PlusCircleIcon className="h-4 w-4 shrink-0 text-blue-500 dark:text-blue-400" />
                          </div>
                        </Card>
                      </div>
                      <h3 className="text-sm leading-none font-semibold text-black dark:text-white">
                        {resumeFileName
                          ? t("VirtualMedia.UploadFileView.selectFileForContinue", {
                              filename: resumeFileName,
                            })
                          : t("VirtualMedia.UploadFileView.selectFile")}
                      </h3>
                      <p className="text-xs leading-none text-slate-700 dark:text-slate-300">
                        {t("VirtualMedia.UploadFileView.supportedFormats")}
                      </p>
                    </div>
                  )}

                  {uploadState === "uploading" && (
                    <div className="w-full max-w-sm space-y-2 text-left">
                      <div className="inline-block">
                        <Card>
                          <div className="p-1">
                            <LuUpload className="h-4 w-4 shrink-0 text-blue-500 dark:text-blue-400" />
                          </div>
                        </Card>
                      </div>
                      <h3 className="leading-non text-lg font-semibold text-black dark:text-white">
                        {t("VirtualMedia.UploadFileView.uploading", {
                          filename: formatters.truncateMiddle(uploadedFileName, 30),
                        })}
                      </h3>
                      <p className="text-xs leading-none text-slate-700 dark:text-slate-300">
                        {formatters.bytes(uploadedFileSize || 0)}
                      </p>
                      <div className="w-full space-y-2">
                        <div className="h-3.5 w-full overflow-hidden rounded-full bg-slate-300 dark:bg-slate-700">
                          <div
                            className="h-3.5 rounded-full bg-blue-700 transition-all duration-500 ease-linear dark:bg-blue-500"
                            style={{ width: `${uploadProgress}%` }}
                          ></div>
                        </div>
                        <div className="flex justify-between text-xs text-slate-600 dark:text-slate-400">
                          <span>
                            {t("VirtualMedia.UploadFileView.uploading", {
                              filename: formatters.truncateMiddle(uploadedFileName, 30),
                            })}
                          </span>
                          <span>
                            {uploadSpeed !== null
                              ? `${formatters.bytes(uploadSpeed)}/s`
                              : t("VirtualMedia.UploadFileView.calculatingSpeed")}
                          </span>
                        </div>
                      </div>
                    </div>
                  )}

                  {uploadState === "success" && (
                    <div className="space-y-1">
                      <div className="inline-block">
                        <Card>
                          <div className="p-1">
                            <LuCheck className="h-4 w-4 shrink-0 text-blue-500 dark:text-blue-400" />
                          </div>
                        </Card>
                      </div>
                      <h3 className="text-sm leading-none font-semibold text-black dark:text-white">
                        {t("VirtualMedia.UploadFileView.uploadSuccessful")}
                      </h3>
                      <p className="text-xs leading-none text-slate-700 dark:text-slate-300">
                        {formatters.truncateMiddle(uploadedFileName, 40)}{" "}
                        {t("VirtualMedia.UploadFileView.uploadedSuccessfullyMessage")}
                      </p>
                    </div>
                  )}
                </div>
              </div>
            </Card>
          </div>
        </div>
        <input
          id="file-upload"
          type="file"
          onChange={handleFileChange}
          className="hidden"
          accept=".iso, .img"
        />
        {fileError && <p className="mt-2 text-sm text-red-600 dark:text-red-400">{fileError}</p>}
      </div>

      {uploadError && (
        <div
          className="mt-2 animate-fadeIn truncate text-sm text-red-600 opacity-0 dark:text-red-400"
          style={{ animationDuration: "0.7s" }}
        >
          {t("VirtualMedia.UploadFileView.errorPrefix")} {uploadError}
        </div>
      )}

      <div
        className="flex w-full animate-fadeIn items-end opacity-0"
        style={{
          animationDuration: "0.7s",
          animationDelay: "0.1s",
        }}
      >
        <div className="flex w-full justify-end space-x-2">
          {uploadState === "uploading" ? (
            <Button
              size="MD"
              theme="light"
              text={t("VirtualMedia.UploadFileView.cancelUpload")}
              onClick={handleCancelUpload}
            />
          ) : (
            <Button
              size="MD"
              theme={uploadState === "success" ? "primary" : "light"}
              text={t("VirtualMedia.UploadFileView.backToOverview")}
              onClick={onBack}
            />
          )}
        </div>
      </div>
    </div>
  );
}

function PreUploadedImageItem({
  name,
  size,
  uploadedAt,
  isSelected,
  incomplete,
  content,
  label,
  fsText,
  driveBadge,
  deleteBlocked,
  downloadHref,
  downloadBlocked,
  onSelect,
  onDelete,
}: {
  name: string;
  size: string;
  uploadedAt: string;
  isSelected: boolean;
  /** Set for an unfinished upload or download: its status, shown in
   * place of the date (amber, with `tooltip`, when interrupted), and the
   * button that continues it (none while it runs; disabled when
   * `onAction` is null). */
  incomplete: {
    status: string;
    tooltip?: string;
    action?: string;
    onAction?: (() => void) | null;
  } | null;
  /** What the file holds, for the icon. */
  content: StorageFile["content"];
  /** The volume label, when the server found one. */
  label: string | null;
  /** The filesystem, when the server recognized the image. */
  fsText: string | null;
  /** Set when this is the drive's image: its mode and state. */
  driveBadge: string | null;
  /** Inserted: the server refuses to delete a referenced file. */
  deleteBlocked: boolean;
  downloadHref: string | null;
  /** Inserted read-write: the target may be mid-write. */
  downloadBlocked: boolean;
  onSelect: () => void;
  onDelete: () => void;
}) {
  const { t } = useTranslation();
  const { canAdmin } = useKvmAccess();
  const isIncomplete = incomplete !== null;
  const ContentIcon = content === "iso" ? LuDisc3 : content === "disk" ? LuHardDrive : LuFile;
  return (
    <label
      htmlFor={name}
      className={cx(
        // Hover is CSS only (group/row): no React state, so rows sliding
        // under the pointer while scrolling cost nothing.
        "group/row flex w-full cursor-pointer items-center justify-between p-3",
        {
          "bg-blue-50 dark:bg-blue-900/20": isSelected,
          "hover:bg-gray-50 dark:hover:bg-slate-700/50": !isSelected,
          "cursor-default": isIncomplete,
        },
      )}
      onClick={() => {
        if (!isIncomplete) {
          onSelect();
        }
      }}
    >
      <div className="flex min-w-0 items-center gap-x-3">
        <ContentIcon aria-hidden className="h-5 w-5 shrink-0 text-slate-500 dark:text-slate-400" />
        <div className="min-w-0 space-y-0.5 select-none">
          <div
            className="flex min-w-0 items-baseline gap-x-1.5 text-sm leading-none font-semibold dark:text-white"
            title={label ? `${label}\n${name}` : name}
          >
            <MediaName label={label} name={formatters.truncateMiddle(name, 45)} size="sm" />
            {driveBadge && (
              <span className="rounded-sm bg-blue-50 px-1.5 py-0.5 text-xs font-medium text-blue-700 dark:bg-blue-900/40 dark:text-blue-300">
                {driveBadge}
              </span>
            )}
          </div>
          <div className="flex items-center text-sm">
            {incomplete ? (
              // In place of the date: what became of the transfer.
              <div
                className={cx("flex items-center gap-x-1", {
                  "text-amber-600 dark:text-amber-400": incomplete.tooltip,
                  "text-blue-700 dark:text-blue-400": !incomplete.tooltip,
                })}
              >
                {incomplete.status}
                {incomplete.tooltip && (
                  <span
                    title={incomplete.tooltip}
                    aria-label={incomplete.tooltip}
                    className="inline-flex cursor-help"
                  >
                    <ExclamationCircleIcon className="h-3.5 w-3.5" />
                  </span>
                )}
              </div>
            ) : (
              <div className="flex items-center gap-x-1 text-slate-600 dark:text-slate-400">
                {uploadedAt}
              </div>
            )}
            <div className="mx-1 h-2.5 w-px bg-slate-300 text-slate-300 dark:bg-slate-600"></div>
            <div className="text-gray-600 dark:text-slate-400">{size}</div>
            {fsText && (
              <>
                <div className="mx-1 h-2.5 w-px bg-slate-300 text-slate-300 dark:bg-slate-600"></div>
                <div className="truncate text-gray-600 dark:text-slate-400">{fsText}</div>
              </>
            )}
          </div>
        </div>
      </div>
      <div className="relative flex items-center gap-x-3 select-none">
        <div className="opacity-0 group-focus-within/row:opacity-100 group-hover/row:opacity-100">
          <div className="flex items-center gap-x-2">
            {(downloadHref || downloadBlocked) && (
              <span
                title={
                  downloadBlocked
                    ? t("VirtualMedia.DeviceFileView.downloadBlocked")
                    : t("VirtualMedia.DeviceFileView.download")
                }
              >
                <Button
                  size="XS"
                  theme="blank"
                  disabled={!downloadHref}
                  LeadingIcon={LuDownload}
                  onClick={e => {
                    e.stopPropagation();
                    e.preventDefault();
                    if (!downloadHref) return;
                    // A plain link (token in the download cookie): the browser streams it to disk.
                    const a = document.createElement("a");
                    a.href = downloadHref;
                    a.download = name;
                    a.click();
                  }}
                />
              </span>
            )}
            <span
              title={
                deleteBlocked
                  ? t("VirtualMedia.DeviceFileView.deleteBlocked")
                  : t("VirtualMedia.DeviceFileView.delete")
              }
            >
              <Button
                size="XS"
                theme="blank"
                disabled={!canAdmin || deleteBlocked}
                LeadingIcon={TrashIcon}
                onClick={e => {
                  e.stopPropagation();
                  onDelete();
                }}
                className="text-red-500 dark:text-red-400"
              />
            </span>
          </div>
        </div>
        {!incomplete ? (
          <input
            type="radio"
            checked={isSelected}
            onChange={onSelect}
            name={name}
            className="h-3 w-3 disabled:opacity-30"
            onClick={e => e.stopPropagation()}
          />
        ) : (
          incomplete.action && (
            <Button
              size="XS"
              theme="light"
              disabled={!incomplete.onAction}
              text={incomplete.action}
              onClick={e => {
                e.stopPropagation();
                incomplete.onAction?.();
              }}
            />
          )
        )}
      </div>
    </label>
  );
}

/** The file name a URL suggests: its last path segment. */
function fileNameOf(url: string): string {
  try {
    return decodeURIComponent(new URL(url).pathname.split("/").pop() ?? "");
  } catch {
    return "";
  }
}

/** Has the device download an image into media/ (start_url_download);
 * the list's panel then shows the progress. */
function DownloadView({
  initialUrl,
  existingNames,
  onBack,
}: {
  initialUrl: string;
  existingNames: string[];
  onBack: () => void;
}) {
  const { t } = useTranslation();
  const [url, setUrl] = useState(initialUrl);
  const [name, setName] = useState(() => fileNameOf(initialUrl));
  // Until the name is typed in, it follows the URL.
  const [nameEdited, setNameEdited] = useState(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const trimmed = name.trim();
  const problem =
    !isHttpUrl(url) || trimmed.length === 0
      ? ""
      : trimmed.includes("/") || trimmed.endsWith(".partial")
        ? t("VirtualMedia.CreateDiskView.invalidName")
        : existingNames.includes(trimmed)
          ? t("VirtualMedia.CreateDiskView.nameExists")
          : null;

  function handleUrlChange(next: string) {
    setUrl(next);
    setError(null);
    if (!nameEdited) setName(fileNameOf(next));
  }

  async function handleStart() {
    setStarting(true);
    setError(null);
    const failure = await startDownload(url, trimmed, { quiet: true });
    setStarting(false);
    if (failure) setError(failure);
    else onBack();
  }

  return (
    <UrlImageForm
      title={t("VirtualMedia.DownloadView.title")}
      description={t("VirtualMedia.DownloadView.description")}
      url={url}
      onUrlChange={handleUrlChange}
    >
      <div className="space-y-3">
        <InputFieldWithLabel
          label={t("VirtualMedia.CreateDiskView.nameLabel")}
          value={name}
          onChange={e => {
            setName(e.target.value);
            setNameEdited(e.target.value !== "");
            setError(null);
          }}
        />
        {(problem || error) && (
          <p className="text-sm text-red-600 dark:text-red-400">{problem || error}</p>
        )}
        <div className="flex justify-end gap-x-2">
          <Button size="MD" theme="blank" text={t("VirtualMedia.Common.back")} onClick={onBack} />
          <Button
            size="MD"
            theme="primary"
            loading={starting}
            disabled={starting || problem !== null}
            text={t("VirtualMedia.DownloadView.downloadButton")}
            onClick={() => handleStart()}
          />
        </div>
      </div>
    </UrlImageForm>
  );
}

/** The device's download, above the image list: progress and speed,
 * cancel; when it failed, why, with retry and discard. */
function DownloadPanel({ download }: { download: UrlDownload }) {
  const { t } = useTranslation();
  const { canAdmin } = useKvmAccess();
  const [retrying, setRetrying] = useState(false);
  const name = download.path.split("/").pop() ?? download.path;
  const { progress } = download;
  const total = Number(progress?.total ?? 0);
  const percent = total > 0 ? Math.min(100, (Number(progress?.received ?? 0) / total) * 100) : 0;
  const failed = !!download.error;
  const reconnecting = !failed && !!progress?.retrying;

  async function handleRetry() {
    setRetrying(true);
    await startDownload(download.url, name);
    setRetrying(false);
  }

  return (
    <Card className="space-y-1.5 px-3 py-2">
      <div className="flex items-center gap-x-2">
        <LuCloudDownload
          aria-hidden
          className={cx("h-4 w-4 shrink-0", {
            "text-blue-700 dark:text-blue-500": !failed && !reconnecting,
            "text-amber-500 dark:text-amber-400": reconnecting,
            "text-red-600 dark:text-red-400": failed,
          })}
        />
        <span
          className="min-w-0 truncate text-sm font-semibold text-black dark:text-white"
          title={download.url}
        >
          {failed
            ? t("VirtualMedia.DownloadPanel.failed", { filename: name })
            : t("VirtualMedia.DownloadPanel.downloading", { filename: name })}
        </span>
        <span className="ml-auto shrink-0 text-xs text-slate-600 tabular-nums dark:text-slate-400">
          {percent.toFixed(0)}%
        </span>
        {canAdmin && (
          <span
            title={
              failed
                ? t("VirtualMedia.DownloadPanel.dismiss")
                : t("VirtualMedia.DownloadPanel.cancel")
            }
          >
            <Button
              size="XS"
              theme="blank"
              LeadingIcon={LuX}
              onClick={() => {
                // Dismissing a failed download keeps the partial, which
                // its row can resume; cancelling a running one drops it.
                if (failed) {
                  void cancelDownload(true);
                } else if (
                  window.confirm(
                    t("VirtualMedia.DownloadPanel.cancelConfirmation", { filename: name }),
                  )
                ) {
                  void cancelDownload(false);
                }
              }}
            />
          </span>
        )}
      </div>
      <TransferProgress progress={progress} error={download.error}>
        {failed && canAdmin && (
          <>
            <Button
              size="XS"
              theme="light"
              loading={retrying}
              text={t("VirtualMedia.DownloadPanel.retry")}
              onClick={() => handleRetry()}
            />
            <Button
              size="XS"
              theme="blank"
              text={t("VirtualMedia.DownloadPanel.discard")}
              onClick={() => cancelDownload(false)}
            />
          </>
        )}
      </TransferProgress>
    </Card>
  );
}

const SIZE_UNITS = { MiB: 1024 ** 2, GiB: 1024 ** 3 } as const;

/** Creates a zero-filled image under media/ (create_disk_image), to mount
 * as DISK_RW and format on the target. */
function CreateDiskView({
  existingNames,
  bytesFree,
  onBack,
  onCreated,
}: {
  existingNames: string[];
  bytesFree: number | null;
  onBack: () => void;
  onCreated: (name: string) => void;
}) {
  const { t } = useTranslation();
  const [name, setName] = useState("disk.img");
  const [amount, setAmount] = useState("1");
  const [unit, setUnit] = useState<keyof typeof SIZE_UNITS>("GiB");
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const trimmed = name.trim();
  // Whole 512-byte sectors; the server also wants at least 1 MiB.
  const size = Math.floor((Number(amount) * SIZE_UNITS[unit]) / 512) * 512;
  const problem =
    trimmed.length === 0 || trimmed.includes("/")
      ? t("VirtualMedia.CreateDiskView.invalidName")
      : existingNames.includes(trimmed)
        ? t("VirtualMedia.CreateDiskView.nameExists")
        : !Number.isFinite(size) || size < 2 * SIZE_UNITS.MiB
          ? t("VirtualMedia.CreateDiskView.tooSmall")
          : bytesFree !== null && size > bytesFree
            ? t("VirtualMedia.CreateDiskView.tooLarge", { free: formatters.bytes(bytesFree) })
            : null;

  async function handleCreate() {
    setCreating(true);
    setError(null);
    const outcome = await request(
      { case: "createDiskImage", value: { path: `${MEDIA_DIR}/${trimmed}`, size: BigInt(size) } },
      { quiet: true },
    );
    setCreating(false);
    if (!outcome.ok) {
      setError(outcome.error);
      return;
    }
    onCreated(trimmed);
  }

  return (
    <div className="w-full space-y-4">
      <ViewHeader
        title={t("VirtualMedia.CreateDiskView.title")}
        description={t("VirtualMedia.CreateDiskView.description")}
      />
      <div className="animate-fadeIn space-y-3 opacity-0" style={{ animationDuration: "0.7s" }}>
        <InputFieldWithLabel
          label={t("VirtualMedia.CreateDiskView.nameLabel")}
          value={name}
          onChange={e => setName(e.target.value)}
        />
        <div className="flex items-end gap-x-2">
          <div className="grow">
            <InputFieldWithLabel
              label={t("VirtualMedia.CreateDiskView.sizeLabel")}
              type="number"
              min={1}
              value={amount}
              onChange={e => setAmount(e.target.value)}
            />
          </div>
          <div className="flex gap-x-3 pb-2">
            {(Object.keys(SIZE_UNITS) as (keyof typeof SIZE_UNITS)[]).map(u => (
              <label key={u} className="flex items-center text-sm font-medium dark:text-white">
                <input
                  type="radio"
                  name="diskSizeUnit"
                  checked={unit === u}
                  onChange={() => setUnit(u)}
                  className="h-3 w-3 rounded-full"
                />
                <span className="ml-2">{u}</span>
              </label>
            ))}
          </div>
        </div>
        <p className="text-xs text-slate-600 dark:text-slate-400">
          {t("VirtualMedia.CreateDiskView.formatHint")}
        </p>
        {(problem ?? error) && (
          <p className="text-sm text-red-600 dark:text-red-400">{problem ?? error}</p>
        )}
      </div>
      <div className="flex justify-end gap-x-2">
        <Button size="MD" theme="blank" text={t("VirtualMedia.Common.back")} onClick={onBack} />
        <Button
          size="MD"
          theme="primary"
          loading={creating}
          disabled={creating || problem !== null}
          text={t("VirtualMedia.CreateDiskView.createButton")}
          onClick={() => handleCreate()}
        />
      </div>
    </div>
  );
}

/** "Mount Options" for a partitioned disk: write-protected unless asked. */
function AllowWritesToggle({
  checked,
  onChange,
}: {
  checked: boolean;
  onChange: (writable: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-col items-start space-y-1 select-none">
      <span className="text-sm font-semibold text-black dark:text-white">
        {t("VirtualMedia.UsbModeSelector.label")}
      </span>
      <label htmlFor="allow-writes" className="flex items-center">
        <input
          type="checkbox"
          id="allow-writes"
          checked={checked}
          onChange={e => onChange(e.target.checked)}
          className="h-3 w-3 rounded-xs transition-opacity disabled:opacity-30"
        />
        <span className="ml-2 text-sm font-medium text-slate-900 dark:text-white">
          {t("VirtualMedia.UsbModeSelector.allowWrites")}
        </span>
      </label>
    </div>
  );
}
