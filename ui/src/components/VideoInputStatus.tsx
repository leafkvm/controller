import { useTranslation } from "react-i18next";

import { StatusItem, StatusPanel } from "@components/ConnectionStatus";
import { VideoInput, VideoSourceRange } from "@/api/gen/video_pb";
import { useLazyProperty, useProperty } from "@/hooks/useProperty";
import { edidName, NO_EDID_PATH } from "@/lib/edid";
import { COLOR_SPACE_LABELS, ENCODING_LABELS, inputStatusText } from "@/lib/videoDiagnostics";

/** How often the +5V reading refreshes while the panel is open. */
const METRICS_INTERVAL_MS = 2000;

function useInputName(): string {
  const { t } = useTranslation();
  const vga = useProperty("activeVideoInput")?.input === VideoInput.VGA;
  return t(vga ? "SettingsVideo.VideoInput.Vga" : "SettingsVideo.VideoInput.Hdmi");
}

/** Mounted only while open, so the +5V is polled only then. */
function VideoInputPanel({ locked }: { locked: boolean }) {
  const { t } = useTranslation();
  const video = useProperty("videoInputState");
  const edidConfig = useProperty("edidConfig");
  const vga = useProperty("activeVideoInput")?.input === VideoInput.VGA;
  const metrics = useLazyProperty("systemMetrics", METRICS_INTERVAL_MS);
  const inputName = useInputName();

  const edidPath = vga ? edidConfig?.vga : edidConfig?.hdmi;
  const signal = locked ? video : undefined;
  const color = signal?.color;
  const timings = signal?.timings;
  const range =
    color?.range === VideoSourceRange.LIMITED
      ? t("StatusPopover.RangeLimited")
      : color?.range === VideoSourceRange.FULL
        ? t("StatusPopover.RangeFull")
        : undefined;

  const rows = [
    {
      name: t("StatusPopover.Resolution"),
      value: signal && `${signal.width}x${signal.height}${timings?.interlaced ? "i" : ""}`,
    },
    {
      name: t("StatusPopover.RefreshRate"),
      value: signal?.framesPerSecond ? `${signal.framesPerSecond.toFixed(2)} Hz` : undefined,
    },
    { name: t("StatusPopover.ColorFormat"), value: color && ENCODING_LABELS[color.encoding] },
    {
      name: t("StatusPopover.BitDepth"),
      value: color?.bitsPerComponent ? `${color.bitsPerComponent}-bit` : undefined,
    },
    { name: t("StatusPopover.ColorSpace"), value: color && COLOR_SPACE_LABELS[color.space] },
    { name: t("StatusPopover.Range"), value: range },
    {
      name: t("StatusPopover.PixelClock"),
      value: timings?.pixelClockHz
        ? `${(Number(timings.pixelClockHz) / 1e6).toFixed(2)} MHz`
        : undefined,
    },
    {
      name: t("StatusPopover.Edid"),
      value: edidPath && edidPath !== NO_EDID_PATH ? edidName(edidPath) : undefined,
    },
    {
      name: t("StatusPopover.Hdmi5v"),
      value: metrics && `${(metrics.hdmi5vMv / 1000).toFixed(2)} V`,
    },
  ].filter((row): row is { name: string; value: string } => Boolean(row.value));

  return (
    <StatusPanel
      title={inputName}
      value={
        locked ? undefined : (video && inputStatusText(t, video)) || t("SettingsSystemInfo.NoInput")
      }
      rows={rows}
      settingsPath="/settings/video"
    />
  );
}

/** The input in the info bar: its resolution while locked, a grey "Video"
 * otherwise. A click shows what the source sends, the EDID presented to it
 * and the +5V it drives. */
export default function VideoInputStatus({
  label,
  onOpenChange,
}: {
  /** The resolution and rate; undefined without a locked signal. */
  label?: string;
  onOpenChange: (name: string, open: boolean) => void;
}) {
  const { t } = useTranslation();
  const inputName = useInputName();
  const text = label ?? t("StatusPopover.Video");
  return (
    <StatusItem
      name="status-video"
      title={`${inputName}: ${label ?? t("SettingsSystemInfo.NoInput")}`}
      state={label ? "up" : "off"}
      label={text}
      onOpenChange={onOpenChange}
      panel={<VideoInputPanel locked={label !== undefined} />}
    />
  );
}
