import { useState } from "react";
import { useNavigate } from "react-router";
import { useTranslation } from "react-i18next";

import { MacroForm } from "@/components/MacroForm";
import { SettingsPageHeader } from "@/components/SettingsPageheader";
import { getSession } from "@/hooks/useKvmClient";
import { writeMacro } from "@/lib/macros";
import notifications from "@/notifications";

export default function SettingsMacrosAddRoute() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const [saving, setSaving] = useState(false);

  const save = async (name: string, script: string) => {
    const session = getSession();
    if (!session) throw new Error(t("SettingsMacros.Errors.DeviceNotConnected"));
    setSaving(true);
    try {
      await writeMacro(session, name, script, false);
      notifications.success(t("SettingsMacros.Notifications.Created", { name }));
      navigate("..#macros");
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsMacros.Add.Title")}
        description={t("SettingsMacros.Add.Description")}
      />
      <MacroForm
        initialName=""
        initialScript=""
        onSubmit={save}
        onCancel={() => navigate("..#macros")}
        isSubmitting={saving}
      />
    </div>
  );
}
