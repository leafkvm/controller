import { useTranslation } from "react-i18next";

import type { DisplaySettings } from "@/api/gen/system_pb";
import { Rotation } from "@/api/gen/system_pb";
import { Checkbox } from "@/components/Checkbox";
import LoadingSpinner from "@/components/LoadingSpinner";
import { SettingsPageHeader } from "@components/SettingsPageheader";
import { SettingsSectionHeader } from "@components/SettingsSectionHeader";
import { UsbDeviceSetting } from "@components/UsbDeviceSetting";
import { UsbInfoSetting } from "@components/UsbInfoSetting";
import { SettingsItem } from "@routes/devices.$id.settings";
import { setProperty, useProperty } from "@/hooks/useProperty";
import { useScrollToHash } from "@/hooks/useScrollToHash";
import { SelectMenuBasic } from "@components/SelectMenuBasic";

import notifications from "../notifications";

export default function SettingsHardwareRoute() {
  const { t } = useTranslation();
  // Pushed properties: `undefined` until the on-connect burst lands. The
  // display settings used to be mirrored into the persisted settings
  // store; they are device state, so they live in the property cache now
  // and the store field is gone.
  const displaySettings = useProperty("displaySettings");
  const netLed = useProperty("netLed");
  // `/settings/hardware#usb` (the header's USB card, the mouse and
  // keyboard pages' links) lands on the USB section.
  useScrollToHash();

  const handleDisplaySettingsChange = async (patch: Partial<DisplaySettings>) => {
    if (!displaySettings) return;
    const next = { ...displaySettings, ...patch };
    // If the user has set the display to dim after it turns off, set the
    // dim_after value to never.
    if (next.dimAfterSecs > next.offAfterSecs && next.offAfterSecs !== 0) {
      next.dimAfterSecs = 0;
    }
    // Read-modify-write: `display_settings` is one message and
    // set_property replaces all of it.
    const outcome = await setProperty("displaySettings", next);
    if (!outcome.ok) return;
    notifications.success(t("SettingsHardware.DisplaySettingsUpdated"));
  };

  const handleNetLedChange = async (enabled: boolean) => {
    // No optimistic echo: the new value arrives as a `net_led`
    // property_update (the marker file is watched, so a shell-side change
    // shows up here too).
    await setProperty("netLed", { enabled });
  };

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsHardware.Title")}
        description={t("SettingsHardware.Description")}
      />
      <div className="space-y-4">
        <SettingsItem
          title={t("SettingsHardware.DisplayOrientation.Title")}
          description={t("SettingsHardware.DisplayOrientation.Description")}
        >
          <SelectMenuBasic
            size="SM"
            label=""
            value={displaySettings && String(displaySettings.rotate)}
            options={[
              {
                value: String(Rotation.R270),
                label: t("SettingsHardware.DisplayOrientation.Options.Normal"),
              },
              {
                value: String(Rotation.R90),
                label: t("SettingsHardware.DisplayOrientation.Options.Inverted"),
              },
              {
                value: String(Rotation.R0),
                label: t("SettingsHardware.DisplayOrientation.Options.LeftExperimental"),
              },
              {
                value: String(Rotation.R180),
                label: t("SettingsHardware.DisplayOrientation.Options.RightExperimental"),
              },
            ]}
            onChange={e =>
              void handleDisplaySettingsChange({ rotate: Number(e.target.value) as Rotation })
            }
          />
        </SettingsItem>
        <SettingsItem
          title={t("SettingsHardware.DisplayBrightness.Title")}
          description={t("SettingsHardware.DisplayBrightness.Description")}
        >
          <SelectMenuBasic
            size="SM"
            label=""
            value={displaySettings && String(displaySettings.maxBrightness)}
            options={[
              { value: "20", label: t("SettingsHardware.DisplayBrightness.Options.Low") },
              { value: "60", label: t("SettingsHardware.DisplayBrightness.Options.Medium") },
              { value: "255", label: t("SettingsHardware.DisplayBrightness.Options.High") },
            ]}
            onChange={e =>
              void handleDisplaySettingsChange({ maxBrightness: parseInt(e.target.value) })
            }
          />
        </SettingsItem>
        {/* <SettingsItem
          title="Enable Ctrl+Alt+Del Action Bar"
          description="Enable or disable the action bar action for sending a Ctrl+Alt+Del to the host"
        >
          <Checkbox
            checked={actionBarConfig.ctrlAltDel}
            onChange={onActionBarItemChange("ctrlAltDel")}
          />
        </SettingsItem> */}
        {displaySettings !== undefined && (
          <>
            <SettingsItem
              title={t("SettingsHardware.DimAfter.Title")}
              description={t("SettingsHardware.DimAfter.Description")}
            >
              <SelectMenuBasic
                size="SM"
                label=""
                value={String(displaySettings.dimAfterSecs)}
                options={[
                  { value: "0", label: t("SettingsHardware.TimeOptions.Never") },
                  { value: "60", label: t("SettingsHardware.TimeOptions.1Minute") },
                  { value: "120", label: t("SettingsHardware.TimeOptions.2Minutes") },
                  { value: "300", label: t("SettingsHardware.TimeOptions.5Minutes") },
                  { value: "600", label: t("SettingsHardware.TimeOptions.10Minutes") },
                  { value: "1800", label: t("SettingsHardware.TimeOptions.30Minutes") },
                  { value: "3600", label: t("SettingsHardware.TimeOptions.1Hour") },
                ]}
                onChange={e =>
                  void handleDisplaySettingsChange({ dimAfterSecs: parseInt(e.target.value) })
                }
              />
            </SettingsItem>
            <SettingsItem
              title={t("SettingsHardware.TurnOffAfter.Title")}
              description={t("SettingsHardware.TurnOffAfter.Description")}
            >
              <SelectMenuBasic
                size="SM"
                label=""
                value={String(displaySettings.offAfterSecs)}
                options={[
                  { value: "0", label: t("SettingsHardware.TimeOptions.Never") },
                  { value: "300", label: t("SettingsHardware.TimeOptions.5Minutes") },
                  { value: "600", label: t("SettingsHardware.TimeOptions.10Minutes") },
                  { value: "1800", label: t("SettingsHardware.TimeOptions.30Minutes") },
                  { value: "3600", label: t("SettingsHardware.TimeOptions.1Hour") },
                ]}
                onChange={e =>
                  void handleDisplaySettingsChange({ offAfterSecs: parseInt(e.target.value) })
                }
              />
            </SettingsItem>
          </>
        )}
        <SettingsItem
          title={t("SettingsHardware.WakeOnActivity.Title")}
          description={t("SettingsHardware.WakeOnActivity.Description")}
        >
          {displaySettings === undefined ? (
            <LoadingSpinner className="h-5 w-5 text-blue-500 dark:text-blue-400" />
          ) : (
            <Checkbox
              checked={displaySettings.wakeOnActivity}
              onChange={e => void handleDisplaySettingsChange({ wakeOnActivity: e.target.checked })}
            />
          )}
        </SettingsItem>
        <p className="text-xs text-slate-600 dark:text-slate-400">
          {t("SettingsHardware.WakeNote")}
        </p>
        <SettingsItem
          title={t("SettingsHardware.NetworkLed.Title")}
          description={t("SettingsHardware.NetworkLed.Description")}
        >
          {netLed === undefined ? (
            <LoadingSpinner className="h-5 w-5 text-blue-500 dark:text-blue-400" />
          ) : (
            <Checkbox
              checked={netLed.enabled}
              onChange={e => void handleNetLedChange(e.target.checked)}
            />
          )}
        </SettingsItem>
      </div>

      <div className="h-px w-full bg-slate-800/10 dark:bg-slate-300/20" />

      {/* What the KVM presents to the target over USB. Mounting images
          stays in the virtual media popover. */}
      <div id="usb" className="scroll-mt-4 space-y-4">
        <SettingsSectionHeader
          title={t("SettingsUsb.Title")}
          description={t("SettingsUsb.Description")}
        />
        <UsbDeviceSetting />
        <UsbInfoSetting />
      </div>
    </div>
  );
}
