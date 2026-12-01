import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate, useSearchParams } from "react-router";

import LoadingSpinner from "@/components/LoadingSpinner";
import { SimpleEDIDEditor } from "@/components/SimpleEDIDEditor";
import { useSessionData } from "@/hooks/useSessionData";
import { isBuiltinEdid, readEdidFile } from "@/lib/edid";
import notifications from "@/notifications";

export default function SettingsVideoEdidAddRoute() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const [params] = useSearchParams();
  const editPath = params.get("edit") ?? undefined;
  const kindParam = params.get("kind");
  const nameParam = params.get("name") ?? undefined;

  // Route-relative navigation: this route is registered as a direct child of
  // the `video` container, so a single ".." walks back to the video index.
  const goBack = () => navigate("..", { replace: true, relative: "route" });

  const builtin = editPath !== undefined && isBuiltinEdid(editPath);
  useEffect(() => {
    if (!builtin) return;
    notifications.error(t("SettingsVideo.EdidForm.NotFound"));
    goBack();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [builtin, t]);

  const { data: initialFile } = useSessionData(
    editPath !== undefined && !builtin ? editPath : null,
    session => readEdidFile(session, editPath ?? ""),
    {
      onError: () => {
        notifications.error(t("SettingsVideo.EdidForm.NotFound"));
        goBack();
      },
    },
  );
  const ready = editPath === undefined || initialFile !== undefined;

  if (!ready) {
    return (
      <div className="flex justify-center p-8">
        <LoadingSpinner className="h-6 w-6" />
      </div>
    );
  }

  const kind: "auto" | "hex" = editPath
    ? /\.hex$/i.test(editPath)
      ? "hex"
      : "auto"
    : kindParam === "hex"
      ? "hex"
      : "auto";

  return (
    <SimpleEDIDEditor
      kind={kind}
      initialFile={initialFile}
      initialName={nameParam}
      path={editPath}
      onCancel={goBack}
      onSaved={goBack}
    />
  );
}
