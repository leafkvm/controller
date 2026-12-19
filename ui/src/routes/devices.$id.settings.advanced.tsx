import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";

import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { RebootMode } from "@/api/gen/system_pb";
import { downloadImage } from "@/lib/download";
import { request, requestValue } from "@/hooks/useKvmClient";

import { Button } from "../components/Button";
import { KvmrcEditor } from "../components/KvmrcEditor";
import { SettingsPageHeader } from "../components/SettingsPageheader";
import { SshKeysEditor } from "../components/SshKeysEditor";
import { WlanCountry } from "../components/WlanCountry";

import { SettingsItem } from "./devices.$id.settings";

export default function SettingsAdvancedRoute() {
  const { navigateTo } = useDeviceUiNavigation();
  const { t } = useTranslation();
  const [kvmrcOpen, setKvmrcOpen] = useState(false);

  const handleResetConfig = useCallback(async () => {
    if (prompt(t("SettingsAdvanced.FactoryReset.Confirm")) !== "yes") return;
    const outcome = await request({ case: "factoryReset", value: {} });
    if (!outcome.ok) return;
    navigateTo("/reset");
  }, [navigateTo, t]);

  const handleBootMenu = useCallback(async () => {
    if (!confirm(t("SettingsAdvanced.BootMenu.Confirm"))) return;
    const outcome = await request({ case: "reboot", value: { mode: RebootMode.LOADER } });
    if (!outcome.ok) return;
    navigateTo("/boot-menu");
  }, [navigateTo, t]);

  const handleRequestScreenshot = useCallback(async () => {
    const outcome = await requestValue(
      { case: "requestGuiScreenshot", value: {} },
      "requestGuiScreenshot",
    );
    if (!outcome.ok) return;
    downloadImage(outcome.value.image, "png", "leafkvm-device-screen");
  }, []);

  // Temporarily disabled in Web UI
  // // The rect comes back in the response AND as Property.mouse_calibration;
  // // read the property so another client's calibration shows here too.
  // const calibrationRect = useProperty("mouseCalibration") ?? null;
  // const handleCalibrateResolution = useCallback(
  //   () => request({ case: "calibrateResolution", value: {} }),
  //   [],
  // );

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsAdvanced.Title")}
        description={t("SettingsAdvanced.Description")}
      />

      <div className="space-y-4">
        <SshKeysEditor />

        <SettingsItem
          title={t("SettingsAdvanced.TerminalStartup.Title")}
          description={t("SettingsAdvanced.TerminalStartup.Description")}
        >
          <Button
            size="SM"
            theme="light"
            text={t("SettingsAdvanced.TerminalStartup.Edit")}
            onClick={() => setKvmrcOpen(true)}
          />
        </SettingsItem>
        {kvmrcOpen && <KvmrcEditor onClose={() => setKvmrcOpen(false)} />}

        <SettingsItem
          title={t("SettingsAdvanced.Screenshot.Title")}
          description={t("SettingsAdvanced.Screenshot.Description")}
        >
          <Button
            size="SM"
            theme="light"
            text={t("SettingsAdvanced.Screenshot.Button")}
            onClick={() => handleRequestScreenshot()}
          />
        </SettingsItem>

        {/* Temporarily disabled in Web UI
        <SettingsItem
          title={t("SettingsAdvanced.CalibrateResolution.Title")}
          description={t("SettingsAdvanced.CalibrateResolution.Description")}
        >
          <div className="flex items-center gap-x-3">
            {calibrationRect && (
              <span className="text-xs text-slate-600 dark:text-slate-400">
                {t("SettingsAdvanced.CalibrateResolution.Result", {
                  x: calibrationRect.x,
                  y: calibrationRect.y,
                  w: calibrationRect.w,
                  h: calibrationRect.h,
                  fw: calibrationRect.frameWidth,
                  fh: calibrationRect.frameHeight,
                })}
              </span>
            )}
            <Button
              size="SM"
              theme="light"
              text={t("SettingsAdvanced.CalibrateResolution.Button")}
              onClick={handleCalibrateResolution}
            />
          </div>
        </SettingsItem>
        */}

        <SettingsItem
          title={t("SettingsAdvanced.WlanCountry.Title")}
          description={t("SettingsAdvanced.WlanCountry.Description")}
        >
          <WlanCountry />
        </SettingsItem>

        <SettingsItem
          title={t("SettingsAdvanced.BootMenu.Title")}
          description={t("SettingsAdvanced.BootMenu.Description")}
        >
          <Button
            size="SM"
            theme="light"
            text={t("SettingsAdvanced.BootMenu.Button")}
            onClick={() => void handleBootMenu()}
          />
        </SettingsItem>

        <SettingsItem
          title={t("SettingsAdvanced.FactoryReset.Title")}
          description={t("SettingsAdvanced.FactoryReset.Description")}
        >
          <Button
            size="SM"
            theme="light"
            text={t("SettingsAdvanced.FactoryReset.Button")}
            onClick={() => void handleResetConfig()}
          />
        </SettingsItem>
      </div>
    </div>
  );
}
