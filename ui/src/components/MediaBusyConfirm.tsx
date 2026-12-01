import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/ConfirmDialog";
import { settleMediaBusy, useMediaBusyStore } from "@/hooks/useVirtualMedia";

/** The MEDIA_BUSY prompt behind `requestEject`. Rendered once, by the
 * device route, so it outlives the popover that asked. */
export default function MediaBusyConfirm() {
  const { t } = useTranslation();
  const pending = useMediaBusyStore(state => state.pending);
  const [forcing, setForcing] = useState(false);

  return (
    <ConfirmDialog
      open={pending !== null}
      onClose={() => void settleMediaBusy(false)}
      variant="warning"
      title={t("VirtualMedia.BusyConfirm.title")}
      description={t("VirtualMedia.BusyConfirm.description")}
      confirmText={t("VirtualMedia.BusyConfirm.actionEject")}
      isConfirming={forcing}
      onConfirm={() => {
        setForcing(true);
        void settleMediaBusy(true).finally(() => setForcing(false));
      }}
    />
  );
}
