import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";

import { setProperty, useProperty } from "@/hooks/useProperty";
import { SelectMenuBasic } from "@components/SelectMenuBasic";
import { JigglerSetting, type JigglerConfig } from "@components/JigglerSetting";

import notifications from "../notifications";
import { SettingsItem } from "../routes/devices.$id.settings";

import SettingsNestedSection from "./SettingsNestedSection";

/** The jiggler's presets and custom schedule (`Property.jiggler`). It
 * nudges the relative mouse, so it is shown disabled while that USB
 * function is off. */
export function MouseJiggler() {
  const { t } = useTranslation();
  // `Property.jiggler` carries the enabled flag AND the schedule in one
  // message, so the old two-step read (getJigglerState then
  // getJigglerConfig) collapses into one property, and the
  // setJigglerState + setJigglerConfig pair — which used to race — is one
  // read-modify-write.
  const jiggler = useProperty("jiggler");
  // Until the first push the function counts as on, as for the mouse modes.
  const relativeMouse = useProperty("usbConfig")?.relativeMouse ?? true;
  // "Custom" is a UI mode, not a device state: it stays selected while
  // the user edits the form, before anything is saved.
  const [customSelected, setCustomSelected] = useState(false);

  const jigglerOptions = [
    { value: "disabled", label: t("SettingsMouse.Jiggler.Options.Disabled"), config: null },
    {
      value: "frequent",
      label: t("SettingsMouse.Jiggler.Options.Frequent"),
      config: {
        inactivityLimitSeconds: 30,
        jitterPercentage: 25,
        scheduleCrontab: "*/30 * * * * *",
      },
    },
    {
      value: "standard",
      label: t("SettingsMouse.Jiggler.Options.Standard"),
      config: {
        inactivityLimitSeconds: 60,
        jitterPercentage: 25,
        scheduleCrontab: "0 * * * * *",
      },
    },
    {
      value: "light",
      label: t("SettingsMouse.Jiggler.Options.Light"),
      config: {
        inactivityLimitSeconds: 300,
        jitterPercentage: 25,
        scheduleCrontab: "0 */5 * * * *",
      },
    },
  ] as const;

  type JigglerValues = (typeof jigglerOptions)[number]["value"] | "custom";

  const currentJigglerConfig: JigglerConfig | undefined = jiggler && {
    inactivityLimitSeconds: jiggler.inactivityLimitSeconds,
    jitterPercentage: jiggler.jitterPercentage,
    scheduleCrontab: jiggler.scheduleCrontab,
  };

  // Derived from the pushed value rather than mirrored into state, so a
  // change made by another client shows up here too.
  const selectedJigglerOption: JigglerValues | null = customSelected
    ? "custom"
    : !jiggler
      ? null
      : !jiggler.enabled
        ? "disabled"
        : (jigglerOptions.find(
            o =>
              o.config &&
              o.config.inactivityLimitSeconds === jiggler.inactivityLimitSeconds &&
              o.config.jitterPercentage === jiggler.jitterPercentage &&
              o.config.scheduleCrontab === jiggler.scheduleCrontab,
          )?.value ?? "custom");

  const saveJigglerConfig = useCallback(
    async (jigglerConfig: JigglerConfig) => {
      // Enabling and configuring are the same write now. Read-modify-write
      // anyway: `Jiggler` may grow fields, and set_property replaces the
      // whole message.
      const outcome = await setProperty("jiggler", { enabled: true, ...jigglerConfig });
      if (!outcome.ok) return;
      notifications.success(t("SettingsMouse.Jiggler.SaveSuccess"));
    },
    [t],
  );

  const handleJigglerChange = async (option: JigglerValues) => {
    if (option === "custom") {
      // Nothing is written until the user presses "Save" in the form.
      setCustomSelected(true);
      return;
    }
    setCustomSelected(false);

    if (option === "disabled") {
      // Read-modify-write: disabling must not wipe the schedule.
      const outcome = await setProperty("jiggler", { enabled: false });
      if (!outcome.ok) return;
      notifications.success(t("SettingsMouse.Jiggler.SaveSuccess"));
      return;
    }

    const jigglerConfig = jigglerOptions.find(o => o.value === option)?.config;
    if (!jigglerConfig) {
      notifications.error(t("SettingsMouse.Jiggler.ErrorSettingConfig"));
      return;
    }

    await saveJigglerConfig(jigglerConfig);
  };

  return (
    <>
      <SettingsItem
        title={t("SettingsMouse.Jiggler.Title")}
        description={
          relativeMouse
            ? t("SettingsMouse.Jiggler.Description")
            : t("SettingsMouse.Jiggler.NeedsRelativeMouse")
        }
      >
        <SelectMenuBasic
          size="SM"
          label=""
          // Inert until the first `jiggler` push (`setProperty` refuses
          // to merge before it), which an undefined value gives.
          disabled={!relativeMouse}
          value={selectedJigglerOption ?? undefined}
          options={[
            ...jigglerOptions.map(option => ({
              value: option.value,
              label: option.label,
            })),
            { value: "custom", label: t("SettingsMouse.Jiggler.Options.Custom") },
          ]}
          onChange={e => {
            void handleJigglerChange(e.target.value as JigglerValues);
          }}
        />
      </SettingsItem>

      {relativeMouse && selectedJigglerOption === "custom" && (
        <SettingsNestedSection>
          <JigglerSetting
            onSave={config => void saveJigglerConfig(config)}
            defaultJigglerState={currentJigglerConfig}
          />
        </SettingsNestedSection>
      )}
    </>
  );
}
