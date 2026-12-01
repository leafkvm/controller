import { useMemo, useCallback, useState } from "react";
import { useTranslation } from "react-i18next";

import type { UsbConfig } from "@/api/gen/usb_pb";
import { setProperty, useProperty } from "@/hooks/useProperty";
import { Button } from "@components/Button";

import notifications from "../notifications";
import { SettingsItem } from "../routes/devices.$id.settings";

import { InputFieldWithLabel } from "./InputField";
import { SelectMenuBasic } from "./SelectMenuBasic";
import Fieldset from "./Fieldset";

const generatedSerialNumber = [generateNumber(1, 9), generateHex(7, 7), 0, 1].join("&");

function generateNumber(min: number, max: number) {
  return Math.floor(Math.random() * (max - min + 1) + min);
}

function generateHex(min: number, max: number) {
  const len = generateNumber(min, max);
  const n = (Math.random() * 0xfffff * 1000000).toString(16);
  return n.slice(0, len);
}

/**
 * The identity half of `Property.usb_config` (see `UsbDeviceSetting` for
 * the gadget-function half and the shared-message hazard).
 *
 * `vendor_id`/`product_id` are `uint32` on the wire and `"0x1d6b"`-style
 * strings in this form, so they are parsed and formatted at the edge.
 */
export interface UsbIdentity {
  vendor_id: string;
  product_id: string;
  serial_number: string;
  manufacturer: string;
  product: string;
}

const usbConfigs = [
  {
    label: "Default",
    value: "USB Emulation Device",
  },
  {
    label: "Logitech Universal Adapter",
    value: "Logitech USB Input Device",
  },
  {
    label: "Microsoft Wireless MultiMedia Keyboard",
    value: "Wireless MultiMedia Keyboard",
  },
  {
    label: "Dell Multimedia Pro Keyboard",
    value: "Multimedia Pro Keyboard",
  },
];

type UsbConfigMap = Record<string, UsbIdentity>;

/** `0x1d6b` ⇄ 0x1d6b. Anything unparseable becomes 0, which the server
 * rejects — the inputs already enforce the `0xNNNN` pattern. */
function parseUsbId(value: string): number {
  const parsed = Number.parseInt(value.replace(/^0[xX]/, ""), 16);
  return Number.isNaN(parsed) ? 0 : parsed;
}

function formatUsbId(value: number): string {
  return `0x${value.toString(16).padStart(4, "0")}`;
}

function identityFromConfig(config: UsbConfig): UsbIdentity {
  return {
    vendor_id: formatUsbId(config.vendorId),
    product_id: formatUsbId(config.productId),
    serial_number: config.serialNumber,
    manufacturer: config.manufacturer,
    product: config.product,
  };
}

export function UsbInfoSetting() {
  const { t } = useTranslation();
  const usbConfig = useProperty("usbConfig");
  // `getDeviceID` returned a bare string; it is a field of
  // `Property.device_info` now.
  const deviceId = useProperty("deviceInfo")?.deviceId ?? "";
  const [loading, setLoading] = useState(false);
  // "custom" is sticky once chosen, so the form does not close itself
  // when the typed product happens to match a preset.
  const [customOpen, setCustomOpen] = useState(false);

  const usbConfigData: UsbConfigMap = useMemo(
    () => ({
      "USB Emulation Device": {
        vendor_id: "0x1d6b",
        product_id: "0x0104",
        serial_number: deviceId,
        manufacturer: "LeafKVM",
        product: "USB Emulation Device",
      },
      "Logitech USB Input Device": {
        vendor_id: "0x046d",
        product_id: "0xc52b",
        serial_number: generatedSerialNumber,
        manufacturer: "Logitech (x64)",
        product: "Logitech USB Input Device",
      },
      "Wireless MultiMedia Keyboard": {
        vendor_id: "0x045e",
        product_id: "0x005f",
        serial_number: generatedSerialNumber,
        manufacturer: "Microsoft",
        product: "Wireless MultiMedia Keyboard",
      },
      "Multimedia Pro Keyboard": {
        vendor_id: "0x413c",
        product_id: "0x2011",
        serial_number: generatedSerialNumber,
        manufacturer: "Dell Inc.",
        product: "Multimedia Pro Keyboard",
      },
    }),
    [deviceId],
  );

  const matchedProduct =
    usbConfig && usbConfigs.some(u => u.value === usbConfig.product) ? usbConfig.product : "custom";
  const usbConfigProduct = customOpen ? "custom" : matchedProduct;

  const handleUsbConfigChange = useCallback(
    async (identity: UsbIdentity) => {
      setLoading(true);
      // Read-modify-write: the gadget-function toggles (keyboard,
      // absolute/relative mouse, mass storage) share this message, and
      // set_property replaces all of it.
      const outcome = await setProperty("usbConfig", {
        vendorId: parseUsbId(identity.vendor_id),
        productId: parseUsbId(identity.product_id),
        serialNumber: identity.serial_number,
        manufacturer: identity.manufacturer,
        product: identity.product,
      });
      setLoading(false);
      if (!outcome.ok) return;
      // No 2 s re-enumeration sleep: the applied value comes back as a
      // `usb_config` push, and `Property.usb_state` reports the UDC.
      notifications.success(
        t("UsbInfoSetting.Updated", {
          manufacturer: identity.manufacturer,
          product: identity.product,
        }),
      );
    },
    [t],
  );

  return (
    <Fieldset disabled={loading || usbConfig === undefined} className="space-y-4">
      <SettingsItem
        loading={loading}
        title={t("UsbInfoSetting.Identifiers.Title")}
        description={t("UsbInfoSetting.Identifiers.Description")}
      >
        <SelectMenuBasic
          size="SM"
          label=""
          value={usbConfigProduct}
          onChange={e => {
            setCustomOpen(e.target.value === "custom");
            if (e.target.value === "custom") return;
            void handleUsbConfigChange(usbConfigData[e.target.value]);
          }}
          options={[
            { ...usbConfigs[0], label: t("UsbInfoSetting.Presets.Default") },
            { ...usbConfigs[1], label: t("UsbInfoSetting.Presets.Logitech") },
            { ...usbConfigs[2], label: t("UsbInfoSetting.Presets.Microsoft") },
            { ...usbConfigs[3], label: t("UsbInfoSetting.Presets.Dell") },
            { value: "custom", label: t("UsbInfoSetting.Presets.Custom") },
          ]}
        />
      </SettingsItem>
      {usbConfigProduct === "custom" && usbConfig && (
        <div className="space-y-4">
          <USBConfigDialog
            key={usbConfig.product}
            loading={loading}
            current={identityFromConfig(usbConfig)}
            onSetUsbConfig={identity => void handleUsbConfigChange(identity)}
            onRestoreToDefault={() =>
              void handleUsbConfigChange(usbConfigData[usbConfigs[0].value])
            }
          />
        </div>
      )}
    </Fieldset>
  );
}

function USBConfigDialog({
  loading,
  current,
  onSetUsbConfig,
  onRestoreToDefault,
}: {
  loading: boolean;
  current: UsbIdentity;
  onSetUsbConfig: (identity: UsbIdentity) => void;
  onRestoreToDefault: () => void;
}) {
  const { t } = useTranslation();
  // Seeded from the pushed value once (the `key` on the parent remounts
  // this when the device reports a different product), then owned by the
  // form — the inputs are uncontrolled `defaultValue`s, as before.
  const [usbConfigState, setUsbConfigState] = useState<UsbIdentity>(current);

  return (
    <div className="">
      <div className="grid grid-cols-2 gap-4">
        <InputFieldWithLabel
          required
          label={t("UsbInfoSetting.Form.VendorIdLabel")}
          placeholder={t("UsbInfoSetting.Form.VendorIdPlaceholder")}
          pattern="^0[xX][\da-fA-F]{4}$"
          defaultValue={usbConfigState.vendor_id}
          onChange={e => setUsbConfigState({ ...usbConfigState, vendor_id: e.target.value })}
        />
        <InputFieldWithLabel
          required
          label={t("UsbInfoSetting.Form.ProductIdLabel")}
          placeholder={t("UsbInfoSetting.Form.ProductIdPlaceholder")}
          pattern="^0[xX][\da-fA-F]{4}$"
          defaultValue={usbConfigState.product_id}
          onChange={e => setUsbConfigState({ ...usbConfigState, product_id: e.target.value })}
        />
        <InputFieldWithLabel
          required
          label={t("UsbInfoSetting.Form.SerialNumberLabel")}
          placeholder={t("UsbInfoSetting.Form.SerialNumberPlaceholder")}
          defaultValue={usbConfigState.serial_number}
          onChange={e => setUsbConfigState({ ...usbConfigState, serial_number: e.target.value })}
        />
        <InputFieldWithLabel
          required
          label={t("UsbInfoSetting.Form.ManufacturerLabel")}
          placeholder={t("UsbInfoSetting.Form.ManufacturerPlaceholder")}
          defaultValue={usbConfigState.manufacturer}
          onChange={e => setUsbConfigState({ ...usbConfigState, manufacturer: e.target.value })}
        />
        <InputFieldWithLabel
          required
          label={t("UsbInfoSetting.Form.ProductNameLabel")}
          placeholder={t("UsbInfoSetting.Form.ProductNamePlaceholder")}
          defaultValue={usbConfigState.product}
          onChange={e => setUsbConfigState({ ...usbConfigState, product: e.target.value })}
        />
      </div>
      <div className="mt-6 flex gap-x-2">
        <Button
          loading={loading}
          size="SM"
          theme="primary"
          text={t("UsbInfoSetting.Form.UpdateButton")}
          onClick={() => onSetUsbConfig(usbConfigState)}
        />
        <Button
          size="SM"
          theme="light"
          text={t("UsbInfoSetting.Form.RestoreButton")}
          onClick={onRestoreToDefault}
        />
      </div>
    </div>
  );
}
