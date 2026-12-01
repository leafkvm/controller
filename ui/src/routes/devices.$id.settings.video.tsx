import { useTranslation } from "react-i18next";

import { VideoInput, VideoInputMode } from "@/api/gen/video_pb";
import { EDIDLibrarySection } from "@/components/EDIDLibrarySection";
import { setProperty, useProperty } from "@/hooks/useProperty";
import { SettingsPageHeader } from "@components/SettingsPageheader";

import { SelectMenuBasic } from "../components/SelectMenuBasic";

import { SettingsItem } from "./devices.$id.settings";

export default function SettingsVideoRoute() {
  const { t } = useTranslation();
  // A pushed property: `undefined` until the on-connect burst lands,
  // which is also what gates the write below (`setProperty` refuses to
  // merge onto nothing). Encoder settings live on the Encoding page.
  const edidConfig = useProperty("edidConfig");

  // Which input the receiver is actually on — in AUTO mode that is the
  // detect line's verdict, not the setting.
  const activeVideoInput = useProperty("activeVideoInput");
  const activeInputLabel =
    activeVideoInput === undefined
      ? ""
      : t(
          activeVideoInput.input === VideoInput.VGA
            ? "SettingsVideo.VideoInput.Vga"
            : "SettingsVideo.VideoInput.Hdmi",
        );
  const videoInputModeOptions = [
    { value: String(VideoInputMode.AUTO), label: t("SettingsVideo.VideoInput.Auto") },
    { value: String(VideoInputMode.HDMI), label: t("SettingsVideo.VideoInput.Hdmi") },
    { value: String(VideoInputMode.VGA), label: t("SettingsVideo.VideoInput.Vga") },
  ];

  const handleVideoInputModeChange = async (value: string) => {
    // Read-modify-write: `edid_config` also carries both slot paths.
    await setProperty("edidConfig", { mode: Number(value) as VideoInputMode });
    // No local echo: the value comes back as an `edid_config` push.
  };

  return (
    <div className="space-y-6">
      <div className="space-y-4">
        <SettingsPageHeader
          title={t("SettingsVideo.Title")}
          description={t("SettingsVideo.Description")}
        />

        <div className="space-y-4">
          <SettingsItem
            title={
              // Only AUTO leaves the active input undetermined by the setting,
              // so only there is it worth showing.
              edidConfig?.mode === VideoInputMode.AUTO && activeInputLabel !== ""
                ? `${t("SettingsVideo.VideoInput.Title")} ${t("SettingsVideo.VideoInput.Current", { input: activeInputLabel })}`
                : t("SettingsVideo.VideoInput.Title")
            }
            description={t("SettingsVideo.VideoInput.Description")}
          >
            <SelectMenuBasic
              size="SM"
              label=""
              value={edidConfig && String(edidConfig.mode)}
              options={videoInputModeOptions}
              onChange={e => void handleVideoInputModeChange(e.target.value)}
            />
          </SettingsItem>
        </div>
      </div>

      <EDIDLibrarySection />
    </div>
  );
}
