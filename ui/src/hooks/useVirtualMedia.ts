// Virtual-drive helpers shared by the Virtual Media popover, the mount
// dialog and the image library (storage.proto).
//
// The drive is empty, holds an inserted image, or holds an image the
// target ejected. Mounting needs a drive without an inserted medium; the
// user ejects first. Ejecting a DISK_RW disk the target holds the lock on
// fails with ERROR_CODE_MEDIA_BUSY; `requestEject` turns that into a
// confirmation (`MediaBusyConfirm`, rendered once by the device route so
// it survives the popover closing underneath it) and a `force` retry.

import { useEffect, useState } from "react";
import { create } from "zustand";
import type { TFunction } from "i18next";

import { ErrorCode } from "@/api/gen/common_pb";
import type { Response } from "@/api/gen/proto_pb";
import { VirtualMediaMode, type VirtualMediaState } from "@/api/gen/storage_pb";
import { request, type RpcOutcome } from "@/hooks/useKvmClient";

type EjectOutcome = RpcOutcome<Response> | null;

export const useMediaBusyStore = create<{
  pending: ((outcome: EjectOutcome) => void) | null;
  setPending: (pending: ((outcome: EjectOutcome) => void) | null) => void;
}>(set => ({
  pending: null,
  setPending: pending => set({ pending }),
}));

/**
 * EjectMedia, which empties the drive. It returns once the target has
 * seen the empty drive (up to 2 s), so show progress. On MEDIA_BUSY it
 * asks the user, and on confirmation resends with `force`. Resolves to
 * `null` when the user backs out, so callers can tell that apart from a
 * failure, which has already been reported.
 */
export async function requestEject(): Promise<EjectOutcome> {
  const outcome = await request(
    { case: "ejectMedia", value: {} },
    { handles: [ErrorCode.MEDIA_BUSY] },
  );
  if (outcome.ok || outcome.code !== ErrorCode.MEDIA_BUSY) return outcome;
  return new Promise(resolve => {
    // A second busy prompt replaces the first, which counts as cancelled.
    useMediaBusyStore.getState().pending?.(null);
    useMediaBusyStore.getState().setPending(resolve);
  });
}

/** Resolves the open prompt: eject with `force`, or give up. */
export async function settleMediaBusy(confirmed: boolean) {
  const { pending, setPending } = useMediaBusyStore.getState();
  if (!pending) return;
  setPending(null);
  if (!confirmed) {
    pending(null);
    return;
  }
  pending(await request({ case: "ejectMedia", value: { force: true } }));
}

/**
 * `busy` held for `holdMs` after it drops. Windows takes the medium lock
 * only around bursts of writes, so the raw flag can flip several times a
 * second; this keeps the badge readable.
 */
export function useHeldBusy(busy: boolean, holdMs = 1000): boolean {
  const [held, setHeld] = useState(busy);
  useEffect(() => {
    if (busy) {
      // eslint-disable-next-line react-hooks/set-state-in-effect
      setHeld(true);
      return;
    }
    const timer = setTimeout(() => setHeld(false), holdMs);
    return () => clearTimeout(timer);
  }, [busy, holdMs]);
  return busy || held;
}

/** What the drive is doing, for labels and the ActionBar dot.
 * "ejected": the target ejected the medium (or re-attaching it after a
 * reboot failed); the image stays selected so it can be inserted again. */
export type DriveStatus = "empty" | "inserted" | "ejected";

export function driveStatus(state: VirtualMediaState | undefined): DriveStatus {
  if (!state?.source.case) return "empty";
  return state.inserted ? "inserted" : "ejected";
}

/** How the UI names an image's filesystem (`ImageSummary.fs_type`, also
 * `VirtualMediaState.fs_type`). */
export function fsLabel(t: TFunction, fsType: string): string {
  switch (fsType) {
    case "iso9660":
      return "ISO 9660";
    case "udf":
    case "fat12":
    case "fat16":
    case "fat32":
    case "ntfs":
      return fsType.toUpperCase();
    case "exfat":
      return "exFAT";
    case "ext2":
    case "ext3":
    case "ext4":
      return fsType;
    case "unformatted":
      return t("VirtualMedia.Filesystem.unformatted");
    default:
      return t("VirtualMedia.Filesystem.unknown");
  }
}

export function modeLabel(t: TFunction, mode: VirtualMediaMode): string {
  switch (mode) {
    case VirtualMediaMode.CDROM:
      return t("VirtualMedia.UsbModeSelector.cdDvd");
    case VirtualMediaMode.DISK_RO:
      return t("VirtualMedia.UsbModeSelector.diskReadOnly");
    case VirtualMediaMode.DISK_RW:
      return t("VirtualMedia.UsbModeSelector.diskReadWrite");
    default:
      return String(mode);
  }
}

/** Whether the device can fetch `url`: http or https. */
export function isHttpUrl(url: string): boolean {
  try {
    const { protocol } = new URL(url);
    return protocol === "http:" || protocol === "https:";
  } catch {
    return false;
  }
}

/** Default mode for a file name: discs as CD-ROM, anything else as a
 * write-protected disk (read-write is always a deliberate choice). */
export function defaultModeFor(name: string): VirtualMediaMode | null {
  const lower = name.toLowerCase();
  if (lower.endsWith(".iso")) return VirtualMediaMode.CDROM;
  if (lower.endsWith(".img")) return VirtualMediaMode.DISK_RO;
  return null;
}
