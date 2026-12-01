import { useState } from "react";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import { LuPlus, LuUpload } from "react-icons/lu";
import { useNavigate } from "react-router";

import { RpcError } from "@/api/errors";
import type { FileEntry } from "@/api/gen/files_pb";
import { VideoInput } from "@/api/gen/video_pb";
import { Button } from "@/components/Button";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { EDIDListItem } from "@/components/EDIDListItem";
import LoadingSpinner from "@/components/LoadingSpinner";
import { SettingsSectionHeader } from "@/components/SettingsSectionHeader";
import { getSession, reportFailure } from "@/hooks/useKvmClient";
import { useSessionData } from "@/hooks/useSessionData";
import { setProperty, useProperty } from "@/hooks/useProperty";
import {
  DEFAULT_HDMI_EDID_PATH,
  DEFAULT_VGA_EDID_PATH,
  EDID_BUILTIN_DIR,
  EDID_DIR,
  deleteEdidFile,
  edidPath,
  edidName,
  isBuiltinEdid,
  listEdidEntries,
  uniqueEdidName,
  type EdidInput,
} from "@/lib/edid";
import notifications from "@/notifications";

// One library row, derived entirely from the file listing: the backend parses
// each .hex or .json file into the entry's `summary.edid`, so no file is read here.
interface LibraryEntry {
  path: string;
  name: string;
  input: EdidInput;
  builtin: boolean;
  audio: boolean;
  width: number;
  height: number;
  fps: number;
  bytes: number;
  /** Why the server cannot apply this entry; "" when it can. */
  error: string;
}

function toEntry(dir: string, entry: FileEntry): LibraryEntry | null {
  if (entry.summary.case !== "edid") return null;
  const summary = entry.summary.value;
  return {
    path: edidPath(dir, entry),
    name: edidName(entry.name),
    input: summary.analog ? "vga" : "hdmi",
    builtin: isBuiltinEdid(edidPath(dir, entry)),
    audio: summary.audio,
    width: summary.preferredWidth,
    height: summary.preferredHeight,
    fps: summary.preferredFps,
    // The decoded payload length.
    bytes: summary.byteCount,
    error: summary.error,
  };
}

// Every source renders the same "W×H @ fps Hz, Audio" line. An EDID without a
// readable timing shows its byte count instead; one the server cannot apply
// shows why.
function subtitle(entry: LibraryEntry, t: TFunction): string {
  if (entry.error) return entry.error;
  const timing =
    entry.width && entry.height && entry.fps
      ? `${entry.width}×${entry.height} @ ${entry.fps} Hz`
      : t("SettingsVideo.EdidLibrary.ByteCount", { count: entry.bytes });
  const capability = t(
    entry.audio
      ? "SettingsVideo.EdidLibrary.AudioCapability"
      : "SettingsVideo.EdidLibrary.NoAudioCapability",
  );
  return `${timing}, ${capability}`;
}

export function EDIDLibrarySection() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const config = useProperty("edidConfig");
  const activeVideoInput = useProperty("activeVideoInput");
  const activeVga = activeVideoInput?.input === VideoInput.VGA;
  const [pendingRemove, setPendingRemove] = useState<LibraryEntry | null>(null);
  const [removing, setRemoving] = useState(false);

  // The list is the file store, so any store mutation re-lists.
  const { data, error, reload } = useSessionData(
    "edid-library",
    async session => {
      const [user, builtin] = await Promise.all([
        listEdidEntries(session, EDID_DIR),
        listEdidEntries(session, EDID_BUILTIN_DIR).catch(() => [] as FileEntry[]),
      ]);
      return [
        ...builtin.map(entry => toEntry(EDID_BUILTIN_DIR, entry)),
        ...user.map(entry => toEntry(EDID_DIR, entry)),
      ]
        .filter((entry): entry is LibraryEntry => entry !== null)
        .sort(
          (a, b) =>
            Number(b.path === DEFAULT_HDMI_EDID_PATH) - Number(a.path === DEFAULT_HDMI_EDID_PATH),
        );
    },
    {
      refreshOn: "filesChanged",
      onError: reportFailure,
    },
  );
  // Null while loading; a failed listing shows as empty.
  const entries = data ?? (error !== null ? [] : null);

  const apply = async (entry: LibraryEntry) => {
    const outcome = await setProperty("edidConfig", {
      [entry.input === "hdmi" ? "hdmi" : "vga"]: entry.path,
    });
    if (!outcome.ok) return;
    notifications.success(
      t(
        entry.input === "hdmi"
          ? "SettingsVideo.EdidLibrary.AppliedHdmiSuccess"
          : "SettingsVideo.EdidLibrary.AppliedVgaSuccess",
        { label: entry.name },
      ),
    );
  };

  const remove = async () => {
    const entry = pendingRemove;
    const session = getSession();
    if (!entry || entry.builtin || !session) {
      setRemoving(false);
      return;
    }
    try {
      // A file named by edid_config cannot be deleted, so a selected entry is
      // first pointed back at its builtin default; that write also re-applies
      // the default EDID before the file goes away.
      if (config?.hdmi === entry.path) {
        const outcome = await setProperty(
          "edidConfig",
          { hdmi: DEFAULT_HDMI_EDID_PATH },
          { quiet: true },
        );
        if (!outcome.ok) throw RpcError.from(outcome);
      }
      if (config?.vga === entry.path) {
        const outcome = await setProperty(
          "edidConfig",
          { vga: DEFAULT_VGA_EDID_PATH },
          { quiet: true },
        );
        if (!outcome.ok) throw RpcError.from(outcome);
      }
      await deleteEdidFile(session, entry.path);
      notifications.success(t("SettingsVideo.EdidLibrary.DeletedSuccess", { label: entry.name }));
      setPendingRemove(null);
      reload();
    } catch (e) {
      reportFailure(e);
    } finally {
      setRemoving(false);
    }
  };

  const renderInput = (input: EdidInput) => {
    const selectedPath = input === "hdmi" ? config?.hdmi : config?.vga;
    const live = input === "hdmi" ? !activeVga : activeVga;
    // Shown under the active input while applying its selected EDID failed.
    const applyError = live && activeVideoInput?.edidError ? activeVideoInput.edidError : undefined;
    const inputEntries = (entries ?? []).filter(entry => entry.input === input);
    return (
      <div className="space-y-2">
        <div className="flex items-center gap-x-2">
          <h3 className="text-sm font-bold text-black dark:text-white">
            {t(
              input === "hdmi"
                ? "SettingsVideo.EdidLibrary.HdmiGroupTitle"
                : "SettingsVideo.EdidLibrary.VgaGroupTitle",
            )}
          </h3>
          {live && (
            <span className="shrink-0 rounded-sm bg-emerald-100 px-1.5 py-0.5 text-[0.625rem] font-medium uppercase tracking-wide text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-200">
              {t("SettingsVideo.EdidLibrary.LiveBadge")}
            </span>
          )}
        </div>
        {applyError && (
          <p className="text-sm text-red-600 dark:text-red-400">
            {t("SettingsVideo.EdidLibrary.ApplyError", { error: applyError })}
          </p>
        )}
        <div className="space-y-2">
          {inputEntries.map(entry => (
            <EDIDListItem
              key={entry.path}
              name={entry.name}
              subtitle={subtitle(entry, t)}
              invalid={entry.error !== ""}
              invalidLabel={t("SettingsVideo.EdidLibrary.InvalidBadge")}
              builtin={entry.builtin}
              active={entry.path === selectedPath}
              live={live}
              builtinLabel={t("SettingsVideo.EdidLibrary.BuiltinBadge")}
              editLabel={t("SettingsVideo.EdidLibrary.EditAria")}
              removeLabel={t("SettingsVideo.EdidLibrary.DeleteAria")}
              onApply={() => void apply(entry)}
              onEdit={
                entry.builtin
                  ? undefined
                  : () => navigate(`edid/add?edit=${encodeURIComponent(entry.path)}`)
              }
              onRemove={entry.builtin ? undefined : () => setPendingRemove(entry)}
            />
          ))}
        </div>
      </div>
    );
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <SettingsSectionHeader
          title={t("SettingsVideo.EdidLibrary.Title")}
          description={t("SettingsVideo.EdidLibrary.Description")}
        />
        <div className="flex shrink-0 flex-wrap gap-2">
          <Button
            size="SM"
            theme="light"
            LeadingIcon={LuPlus}
            text={t("SettingsVideo.EdidLibrary.CreateButton")}
            onClick={() => {
              const name = uniqueEdidName(
                (entries ?? []).map(entry => entry.name),
                t("SettingsVideo.EdidLibrary.NewEdidName"),
              );
              navigate(`edid/add?kind=auto&name=${encodeURIComponent(name)}`);
            }}
          />
          <Button
            size="SM"
            theme="light"
            LeadingIcon={LuUpload}
            text={t("SettingsVideo.EdidLibrary.UploadButton")}
            onClick={() => navigate("edid/add?kind=hex")}
          />
        </div>
      </div>
      {config === undefined || entries === null ? (
        <div className="flex justify-center p-4">
          <LoadingSpinner className="h-5 w-5 text-blue-500 dark:text-blue-400" />
        </div>
      ) : (
        <div className="space-y-5">
          {renderInput("hdmi")}
          <div className="border-t border-slate-200 dark:border-slate-700" />
          {renderInput("vga")}
        </div>
      )}

      <ConfirmDialog
        open={pendingRemove !== null}
        onClose={() => setPendingRemove(null)}
        title={t("SettingsVideo.EdidLibrary.DeleteConfirmTitle")}
        description={t("SettingsVideo.EdidLibrary.DeleteConfirmDescription", {
          label: pendingRemove?.name ?? "",
        })}
        variant="danger"
        confirmText={t("SettingsVideo.EdidLibrary.DeleteConfirmButton")}
        onConfirm={() => {
          setRemoving(true);
          void remove();
        }}
        isConfirming={removing}
      />
    </div>
  );
}
