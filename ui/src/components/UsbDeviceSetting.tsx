import { useState } from "react";
import { useTranslation } from "react-i18next";

import type { UsbConfig } from "@/api/gen/usb_pb";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { request } from "@/hooks/useKvmClient";
import { setProperty, useProperty } from "@/hooks/useProperty";
import { driveStatus, requestEject } from "@/hooks/useVirtualMedia";

import notifications from "../notifications";
import { SettingsItem } from "../routes/devices.$id.settings";

import Checkbox from "./Checkbox";
import { Button } from "./Button";
import Fieldset from "./Fieldset";

// The gadget-function half of `Property.usb_config`.
//
// `getUsbDevices`/`setUsbDevices` and `getUsbConfig`/`setUsbConfig` were
// four RPCs over two disjoint payloads; they are now ONE message, so every
// write here goes through `setProperty`'s read-modify-write. A write that
// sent only these four booleans would clear the identity fields — and one
// that sent only the identity would silently disable keyboard, mouse and
// mass storage. `UsbInfoSetting` is the other half. Both render as flat
// items in the hardware page's USB section; the jiggler that drives the
// relative mouse lives on the mouse page.

type UsbFunctions = Pick<
  UsbConfig,
  "keyboard" | "absoluteMouse" | "relativeMouse" | "gamepad" | "massStorage"
>;

// The title says it all for the HID functions; mass storage alone has a
// description.
const functionKeys = [
  ["keyboard", "Keyboard", false],
  ["absoluteMouse", "AbsoluteMouse", false],
  ["relativeMouse", "RelativeMouse", false],
  ["gamepad", "Gamepad", false],
  ["massStorage", "MassStorage", true],
] as const;

export function UsbDeviceSetting() {
  const { t } = useTranslation();
  const usbConfig = useProperty("usbConfig");
  const mounted = driveStatus(useProperty("virtualMediaState")) !== "empty";
  const [loading, setLoading] = useState(false);
  const [ejectOpen, setEjectOpen] = useState(false);
  const [reconnectOpen, setReconnectOpen] = useState(false);
  const [reconnecting, setReconnecting] = useState(false);

  // Each checkbox applies at once, as the device screen's switches do.
  // Read-modify-write: the identity (vendor/product id, serial,
  // manufacturer, product) lives in the same message. The applied value
  // comes back as a `usb_config` push.
  const apply = async (patch: Partial<UsbFunctions>) => {
    setLoading(true);
    const outcome = await setProperty("usbConfig", patch);
    setLoading(false);
    if (outcome.ok) notifications.success(t("UsbDeviceSetting.Updated"));
  };

  const toggle = (key: keyof UsbFunctions, enabled: boolean) => {
    // Empty the drive first rather than pull a mounted image out from
    // under the target.
    if (key === "massStorage" && !enabled && mounted) {
      setEjectOpen(true);
      return;
    }
    void apply({ [key]: enabled });
  };

  const ejectAndDisable = async () => {
    setLoading(true);
    const outcome = await requestEject();
    setLoading(false);
    setEjectOpen(false);
    if (outcome?.ok) await apply({ massStorage: false });
  };

  // A cable re-plug, for a target that has given up on the device; the
  // virtual drive is left as it is.
  const reconnect = async () => {
    setReconnecting(true);
    await request({ case: "reconnectUsb", value: {} });
    setReconnecting(false);
    setReconnectOpen(false);
  };

  return (
    <Fieldset disabled={loading || usbConfig === undefined} className="space-y-4">
      {mounted && (
        <div className="rounded-sm border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800 dark:border-amber-900/60 dark:bg-amber-950/20 dark:text-amber-200">
          {t("UsbDeviceSetting.MountedWarning")}
        </div>
      )}

      {functionKeys.map(([key, name, described]) => (
        <SettingsItem
          key={key}
          title={t(`UsbDeviceSetting.${name}.Title`)}
          description={described ? t(`UsbDeviceSetting.${name}.Description`) : undefined}
        >
          <Checkbox
            checked={usbConfig?.[key] ?? key === "gamepad"}
            onChange={e => toggle(key, e.target.checked)}
          />
        </SettingsItem>
      ))}

      <SettingsItem
        title={t("UsbDeviceSetting.Reconnect.Title")}
        description={t("UsbDeviceSetting.Reconnect.Description")}
      >
        <Button
          size="SM"
          theme="light"
          text={t("UsbDeviceSetting.Reconnect.Button")}
          onClick={() => setReconnectOpen(true)}
        />
      </SettingsItem>
      <ConfirmDialog
        open={ejectOpen}
        onClose={() => setEjectOpen(false)}
        variant="warning"
        title={t("UsbDeviceSetting.MassStorageOff.ConfirmTitle")}
        description={t("UsbDeviceSetting.MassStorageOff.ConfirmDescription")}
        confirmText={t("UsbDeviceSetting.MassStorageOff.Button")}
        isConfirming={loading}
        onConfirm={() => void ejectAndDisable()}
      />
      <ConfirmDialog
        open={reconnectOpen}
        onClose={() => setReconnectOpen(false)}
        variant="warning"
        title={t("UsbDeviceSetting.Reconnect.ConfirmTitle")}
        description={t("UsbDeviceSetting.Reconnect.ConfirmDescription")}
        confirmText={t("UsbDeviceSetting.Reconnect.Button")}
        isConfirming={reconnecting}
        onConfirm={() => void reconnect()}
      />
    </Fieldset>
  );
}
