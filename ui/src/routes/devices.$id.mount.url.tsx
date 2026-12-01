// "Mount from URL": an image URL typed in or picked from the catalog,
// which the device reads with HTTP range requests.
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { LuCloudDownload } from "react-icons/lu";
import { useNavigate } from "react-router";

import { Button } from "@components/Button";
import Fieldset from "@/components/Fieldset";
import { VirtualMediaMode } from "@/api/gen/storage_pb";
import { request, useKvmAccess } from "@/hooks/useKvmClient";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import { useProperty } from "@/hooks/useProperty";
import { defaultModeFor, isHttpUrl } from "@/hooks/useVirtualMedia";

import { MountDialog, UrlImageForm, UsbModeSelector } from "./devices.$id.mount";

export default function MountUrlRoute() {
  const navigate = useNavigate();
  const [mountInProgress, setMountInProgress] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function handleUrlMount(url: string, mode: VirtualMediaMode) {
    setMountInProgress(true);
    // A failed mount takes over the dialog (MountDialog's error view).
    const outcome = await request(
      { case: "mountHttpMedia", value: { url, mode } },
      { quiet: true },
    );
    setMountInProgress(false);
    if (!outcome.ok) {
      setError(outcome.error);
      return;
    }
    // `virtual_media_state` is broadcast on mount; nothing to read back.
    navigate("..");
  }

  return (
    <MountDialog error={error} onRetry={() => setError(null)}>
      <UrlView
        mountInProgress={mountInProgress}
        onMount={(url, mode) => void handleUrlMount(url, mode)}
      />
    </MountDialog>
  );
}

function UrlView({
  onMount,
  mountInProgress,
}: {
  onMount: (url: string, usbMode: VirtualMediaMode) => void;
  mountInProgress: boolean;
}) {
  const { t } = useTranslation();
  const [usbMode, setUsbMode] = useState<VirtualMediaMode>(VirtualMediaMode.CDROM);
  const [url, setUrl] = useState<string>("");
  const valid = isHttpUrl(url);
  const { canAdmin } = useKvmAccess();
  const { navigateTo } = useDeviceUiNavigation();
  // The storage page downloads one image at a time.
  const download = useProperty("urlDownloadState")?.download;
  const downloading = !!download && !download.error;

  function handleUrlChange(url: string) {
    setUrl(url);
    const mode = defaultModeFor(url.split(/[?#]/)[0] ?? "");
    if (mode !== null) setUsbMode(mode);
  }

  return (
    <UrlImageForm
      title={t("VirtualMedia.UrlView.title")}
      description={t("VirtualMedia.UrlView.description")}
      url={url}
      onUrlChange={handleUrlChange}
      footer={
        ONBOARD_STORAGE_EMULATION_ENABLED &&
        canAdmin && (
          <div className="flex justify-end">
            <span
              title={downloading ? t("VirtualMedia.DeviceFileView.downloadRunning") : undefined}
            >
              <Button
                size="XS"
                theme="light"
                LeadingIcon={LuCloudDownload}
                disabled={downloading}
                text={t("VirtualMedia.UrlView.downloadToStorage")}
                // The storage page opens its download view on this URL.
                onClick={() =>
                  navigateTo("/mount/storage", { state: { downloadUrl: valid ? url : "" } })
                }
              />
            </span>
          </div>
        )
      }
    >
      <div className="flex w-full items-end justify-between">
        <Fieldset disabled={!valid}>
          {/* HTTP media is read-only on the device side. */}
          <UsbModeSelector usbMode={usbMode} setUsbMode={setUsbMode} allowReadWrite={false} />
        </Fieldset>
        <Button
          size="MD"
          theme="primary"
          loading={mountInProgress}
          text={t("VirtualMedia.UrlView.mountButton")}
          onClick={() => onMount(url, usbMode)}
          disabled={mountInProgress || !valid}
        />
      </div>
    </UrlImageForm>
  );
}
