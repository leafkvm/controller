import { useTranslation } from "react-i18next";
import { useState } from "react";
import { LuCopy, LuPenLine, LuPlus, LuTrash2 } from "react-icons/lu";
import { useNavigate } from "react-router";

import { Button } from "@/components/Button";
import Card from "@/components/Card";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import EmptyCard from "@/components/EmptyCard";
import { ListActionButton } from "@/components/ListActionButton";
import LoadingSpinner from "@/components/LoadingSpinner";
import { SettingsSectionHeader } from "@/components/SettingsSectionHeader";
import { getSession, reportFailure } from "@/hooks/useKvmClient";
import { useMacros } from "@/hooks/useMacros";
import { deleteMacro, readMacro, uniqueMacroName, writeMacro, type MacroEntry } from "@/lib/macros";
import notifications from "@/notifications";

/** Shared keyboard and mouse macros, stored as Rhai source. */
export function MacrosSection() {
  const { t } = useTranslation();
  const { macros, loaded } = useMacros();
  const navigate = useNavigate();
  const [pendingDelete, setPendingDelete] = useState<MacroEntry | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const duplicate = async (entry: MacroEntry) => {
    const session = getSession();
    if (!session) return;
    setBusy(entry.path);
    try {
      const script = await readMacro(session, entry.path);
      const name = uniqueMacroName(macros, t("SettingsMacros.List.CopyName", { name: entry.name }));
      await writeMacro(session, name, script, false);
      notifications.success(t("SettingsMacros.Notifications.Duplicated", { name: entry.name }));
    } catch (error) {
      reportFailure(error);
    } finally {
      setBusy(null);
    }
  };

  const remove = async () => {
    const session = getSession();
    if (!session || !pendingDelete) return;
    setBusy(pendingDelete.path);
    try {
      await deleteMacro(session, pendingDelete.path);
      notifications.success(
        t("SettingsMacros.Notifications.Deleted", { name: pendingDelete.name }),
      );
      setPendingDelete(null);
    } catch (error) {
      reportFailure(error);
    } finally {
      setBusy(null);
    }
  };

  return (
    <div id="macros" className="scroll-mt-4 space-y-4">
      <div className="flex items-center justify-between gap-4">
        <SettingsSectionHeader
          title={t("SettingsMacros.Title")}
          description={t("SettingsMacros.Description")}
        />
        <Button
          size="SM"
          theme="primary"
          LeadingIcon={LuPlus}
          text={t("SettingsMacros.List.AddNew")}
          onClick={() => navigate("add")}
        />
      </div>

      {!loaded ? (
        <div
          role="status"
          aria-label={t("SettingsMacros.List.Loading")}
          className="flex justify-center p-8"
        >
          <LoadingSpinner className="h-5 w-5" />
        </div>
      ) : macros.length === 0 ? (
        <EmptyCard
          headline={t("SettingsMacros.Empty.Title")}
          description={t("SettingsMacros.Empty.Description")}
        />
      ) : (
        <div className="space-y-2">
          {macros.map(entry => (
            <Card key={entry.path} className="flex items-center gap-4 px-3 py-2">
              <div className="min-w-0 flex-1">
                <div className="truncate text-sm font-semibold text-slate-900 dark:text-white">
                  {entry.name}
                </div>
              </div>
              <div className="flex gap-1">
                <ListActionButton
                  icon={LuCopy}
                  label={t("SettingsMacros.List.DuplicateAria", { name: entry.name })}
                  disabled={busy === entry.path}
                  onClick={() => void duplicate(entry)}
                />
                <ListActionButton
                  icon={LuPenLine}
                  label={t("SettingsMacros.List.EditAria", { name: entry.name })}
                  disabled={busy === entry.path}
                  onClick={() => navigate(`${encodeURIComponent(entry.name)}/edit`)}
                />
                <ListActionButton
                  icon={LuTrash2}
                  label={t("SettingsMacros.List.DeleteAria", { name: entry.name })}
                  danger
                  disabled={busy === entry.path}
                  onClick={() => setPendingDelete(entry)}
                />
              </div>
            </Card>
          ))}
        </div>
      )}

      <ConfirmDialog
        open={pendingDelete !== null}
        onClose={() => setPendingDelete(null)}
        title={t("SettingsMacros.DeleteDialog.Title")}
        description={t("SettingsMacros.DeleteDialog.Description", {
          name: pendingDelete?.name ?? "",
        })}
        variant="danger"
        confirmText={t("SettingsMacros.Common.Delete")}
        isConfirming={busy === pendingDelete?.path}
        onConfirm={() => void remove()}
      />
    </div>
  );
}
