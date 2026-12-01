import { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { LuX } from "react-icons/lu";
import { useClose } from "@headlessui/react";

import { Button } from "@components/Button";
import { SettingsPageHeader } from "@components/SettingsPageheader";

/** Title of an action-bar popover, with an X in the corner that closes it. */
export function PopoverHeader({
  title,
  description,
  actions,
  onClose,
  closable = true,
}: {
  title: string | ReactNode;
  description?: string | ReactNode;
  /** Sits just left of the X. */
  actions?: ReactNode;
  /** Runs before the popover closes. */
  onClose?: () => void;
  /** Without the X: for small panels that close when the button is clicked again. */
  closable?: boolean;
}) {
  const { t } = useTranslation();
  const close = useClose();

  return (
    <div className="flex items-start justify-between gap-x-2">
      <SettingsPageHeader title={title} description={description} />
      <div className="-mt-0.5 -mr-1.5 flex shrink-0 items-center gap-x-1">
        {actions}
        {closable && (
          <div title={t("Common.Close")}>
            <Button
              size="XS"
              theme="blank"
              LeadingIcon={LuX}
              onClick={() => {
                onClose?.();
                close();
              }}
            />
          </div>
        )}
      </div>
    </div>
  );
}
