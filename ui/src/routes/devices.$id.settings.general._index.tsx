import { useTranslation } from "react-i18next";

import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { Button } from "@components/Button";
import { SelectMenuBasic } from "@components/SelectMenuBasic";
import { ThemeSetting } from "@components/ThemeSetting";
import { UiScaleSetting } from "@components/UiScaleSetting";
import { TimezonePicker } from "@components/TimezonePicker";
import { zoneOffsetLabel } from "@/lib/timezone";
import { RebootMode } from "@/api/gen/system_pb";
import { request, requestValue, useKvmAccess } from "@/hooks/useKvmClient";
import { setProperty, useLazyProperty, useProperty } from "@/hooks/useProperty";
import { useSessionData } from "@/hooks/useSessionData";

import { useDeviceStore } from "../hooks/stores";
import { SettingsPageHeader } from "../components/SettingsPageheader";

import { SettingsItem } from "./devices.$id.settings";

export default function SettingsGeneralRoute() {
  const { t, i18n } = useTranslation();
  // One firmware image carries the whole stack, so there is a single
  // system version to show; `appVersion` exists only to gate features.
  const systemVersion = useDeviceStore(state => state.systemVersion);

  const { navigateTo } = useDeviceUiNavigation();
  const { tier } = useKvmAccess();

  // The configured zone is `Property.timezone_config`; the pickable list
  // is a bulk action (deliberately not a property). An unset zone means
  // the device runs on UTC and nobody has chosen one yet (an explicit
  // "UTC" is a choice); the browser's zone is pinned atop the picker.
  const timezoneConfig = useProperty("timezoneConfig");
  const browserTimezone = Intl.DateTimeFormat().resolvedOptions().timeZone || null;
  // The device's own clock ("%Y-%m-%d %H:%M:%S"), which confirms a change
  // took effect there; minutes are enough, so a slow poll does.
  const deviceTime = useLazyProperty("systemTime", 10_000)?.localTime.slice(0, 16);
  const deviceOffset = timezoneConfig ? zoneOffsetLabel(timezoneConfig.timezone ?? "UTC") : "";
  const language = useProperty("language");
  const preferredLanguage = language?.preferredLanguage ?? null;
  // Board revision from OTP; unset means the descriptor is missing or
  // fails its checksum, which is as much as a person can act on. The
  // product code stays server-side, nothing here is gated on it.
  const deviceInfo = useProperty("deviceInfo");
  const hardwareVersion = !deviceInfo
    ? t("SettingsGeneral.Loading")
    : deviceInfo.hardwareVersion
      ? `v${deviceInfo.hardwareVersion.major}.${deviceInfo.hardwareVersion.minor}`
      : t("SettingsGeneral.HardwareInvalid");
  const { data: timezoneList, error: timezoneListError } = useSessionData(
    "timezones",
    async () => {
      const outcome = await requestValue({ case: "getTimezoneList", value: {} }, "getTimezoneList");
      if (!outcome.ok) throw new Error(outcome.error);
      return outcome.value.zones;
    },
    { onError: error => console.error("Failed to get the timezone list", error) },
  );

  async function handleTimezoneChange(timezone: string) {
    await setProperty("timezoneConfig", { timezone });
  }

  // Get available languages from i18n
  const availableLanguages = Object.keys(i18n.options.resources || {});

  async function handleLanguageChange(languageCode: string | null) {
    // Read-modify-write: `Language` also carries last_webpage_language.
    // The applied value comes back as a push, which `devices.$id.tsx`
    // mirrors into the settings store and hands to i18n.
    await setProperty("language", {
      preferredLanguage: languageCode ?? undefined,
    });
  }

  async function reboot() {
    if (!confirm(t("SettingsGeneral.RebootConfirm"))) return;
    const outcome = await request({ case: "reboot", value: { mode: RebootMode.NORMAL } });
    if (!outcome.ok) return;
    setTimeout(() => {
      navigateTo("/rebooted");
    }, 300);
  }

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsGeneral.Title")}
        description={t("Configure device settings and update preferences")}
      />

      <div className="space-y-4">
        <div className="space-y-4 pb-2">
          {(tier === "read_only" || tier === "control" || tier === "full") && (
            <SettingsItem
              title={t("SettingsGeneral.Role.Title")}
              description={t("SettingsGeneral.Role.Description")}
            >
              <span className="text-sm font-semibold text-black dark:text-white">
                {t(`SettingsAccess.Passwords.${tier}.Title`)}
              </span>
            </SettingsItem>
          )}
          <div>
            <SettingsItem
              title={t("SettingsGeneral.Language.Title")}
              description={t("SettingsGeneral.Language.Description")}
            >
              <SelectMenuBasic
                size="SM"
                label=""
                value={language && (preferredLanguage || "auto")}
                options={[
                  { value: "auto", label: t("SettingsGeneral.Language.Automatic") },
                  ...availableLanguages.map(lang => ({
                    value: lang,
                    label: new Intl.DisplayNames([lang], { type: "language" }).of(lang) || lang,
                  })),
                ]}
                onChange={e => {
                  const selectedValue = e.target.value;
                  void handleLanguageChange(selectedValue === "auto" ? null : selectedValue);
                }}
              />
            </SettingsItem>
          </div>
          <ThemeSetting />
          <UiScaleSetting />
          <SettingsItem
            title={t("SettingsGeneral.Timezone.Title")}
            description={
              <>
                {t("SettingsGeneral.Timezone.DeviceTime")}:{" "}
                {deviceTime ? (
                  // Breaks between date and time only, never inside either.
                  <span className="font-medium tabular-nums">
                    <span className="whitespace-nowrap">{deviceTime.slice(0, 10)}</span>{" "}
                    <span className="whitespace-nowrap">
                      {deviceTime.slice(11)}
                      {deviceOffset && ` (${deviceOffset})`}
                    </span>
                  </span>
                ) : (
                  t("SettingsGeneral.Loading")
                )}
              </>
            }
          >
            <TimezonePicker
              value={timezoneConfig?.timezone}
              zones={timezoneList ?? []}
              browserZone={browserTimezone}
              // Also the list: a configured alias (Europe/Amsterdam) shows
              // under its canonical name (Europe/Brussels) only with it. A
              // list that failed to load is not waited for.
              loading={!timezoneConfig || (timezoneList === undefined && !timezoneListError)}
              onChange={zone => void handleTimezoneChange(zone)}
            />
          </SettingsItem>
          <SettingsItem
            className="mt-2"
            title={t("SettingsGeneral.SystemVersion")}
            description={
              <>
                {t("SettingsGeneral.System")}: {systemVersion || t("SettingsGeneral.Loading")}
                <br />
                {t("SettingsGeneral.Hardware")}: {hardwareVersion}
              </>
            }
          >
            <Button
              size="SM"
              theme="light"
              text={t("SettingsGeneral.UpdateShortcut.Button")}
              onClick={() => navigateTo("/settings/update")}
            />
          </SettingsItem>
          <SettingsItem title={t("SettingsGeneral.Reboot")} description={t("Reboot the device")}>
            <Button
              size="SM"
              theme="light"
              text={t("SettingsGeneral.Reboot")}
              onClick={() => void reboot()}
            />
          </SettingsItem>
        </div>
      </div>
    </div>
  );
}
