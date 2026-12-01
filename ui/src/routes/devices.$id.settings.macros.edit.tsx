import { useState } from "react";
import { useNavigate, useParams } from "react-router";
import { useTranslation } from "react-i18next";

import LoadingSpinner from "@/components/LoadingSpinner";
import { MacroForm } from "@/components/MacroForm";
import { SettingsPageHeader } from "@/components/SettingsPageheader";
import { getSession, reportFailure } from "@/hooks/useKvmClient";
import { useSessionData } from "@/hooks/useSessionData";
import { deleteMacro, macroPath, readMacro, writeMacro } from "@/lib/macros";
import notifications from "@/notifications";

export default function SettingsMacrosEditRoute() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { macroId = "" } = useParams<{ macroId: string }>();
  const originalPath = macroPath(macroId);
  const [saving, setSaving] = useState(false);
  const { data } = useSessionData(
    `macro:${originalPath}`,
    session => readMacro(session, originalPath),
    { refreshOn: "filesChanged", onError: reportFailure },
  );

  const save = async (name: string, script: string) => {
    const session = getSession();
    if (!session) throw new Error(t("SettingsMacros.Errors.DeviceNotConnected"));
    setSaving(true);
    try {
      const nextPath = macroPath(name);
      await writeMacro(session, name, script, nextPath === originalPath);
      if (nextPath !== originalPath) await deleteMacro(session, originalPath);
      notifications.success(t("SettingsMacros.Notifications.Updated", { name }));
      navigate("..#macros");
    } finally {
      setSaving(false);
    }
  };

  if (data === undefined)
    return (
      <div
        role="status"
        aria-label={t("SettingsMacros.List.Loading")}
        className="flex justify-center p-8"
      >
        <LoadingSpinner className="h-5 w-5" />
      </div>
    );

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsMacros.Edit.NamedTitle", { name: macroId })}
        description={t("SettingsMacros.Edit.Description")}
      />
      <MacroForm
        initialName={macroId}
        initialScript={data}
        onSubmit={save}
        onCancel={() => navigate("..#macros")}
        isSubmitting={saving}
        submitText={t("SettingsMacros.Edit.SaveChanges")}
      />
    </div>
  );
}
