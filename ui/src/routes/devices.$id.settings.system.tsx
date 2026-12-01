import { useTranslation } from "react-i18next";

import { usbStateText } from "@/lib/usbStateText";
import {
  VideoSourceRange,
  type VideoSourceColor,
  type VideoSourceTimings,
} from "@/api/gen/video_pb";
import { cx } from "@/tv";
import { GridCard } from "@/components/Card";
import { useLazyProperty, useProperty } from "@/hooks/useProperty";
import { COLOR_SPACE_LABELS, ENCODING_LABELS, inputStatusText } from "@/lib/videoDiagnostics";

import HardwareInfoCard from "../components/HardwareInfoCard";
import { LinkButton } from "../components/Button";
import { SettingsPageHeader } from "../components/SettingsPageheader";
import { SettingsItem } from "./devices.$id.settings";

// Same units as leafkvm-common's format_bytes, so the web page and the
// device's system information page read alike.
function formatBytes(bytes: number): string {
  const units = ["KB", "MB", "GB", "TB", "PB"];
  if (bytes < 1024) return `${bytes} bytes`;
  let size = bytes / 1024;
  let unit = 0;
  while (size >= 1023.95 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return `${size.toFixed(1)} ${units[unit]}`;
}

function formatUptime(secs: number, days: (n: number) => string): string {
  const d = Math.floor(secs / 86_400);
  const hh = String(Math.floor((secs % 86_400) / 3_600)).padStart(2, "0");
  const mm = String(Math.floor((secs % 3_600) / 60)).padStart(2, "0");
  return d > 0 ? `${days(d)}, ${hh}:${mm}` : `${hh}:${mm}`;
}

const RANGE_LABELS: Partial<Record<VideoSourceRange, string>> = {
  [VideoSourceRange.LIMITED]: "limited range",
  [VideoSourceRange.FULL]: "full range",
};

/** What the source signals, in HDMI's own terms so not translated; anything
 * it leaves unspecified is left out. */
function inputColorText(color: VideoSourceColor): string {
  return [
    ENCODING_LABELS[color.encoding],
    color.bitsPerComponent ? `${color.bitsPerComponent}-bit` : undefined,
    COLOR_SPACE_LABELS[color.space],
    RANGE_LABELS[color.range],
  ]
    .filter(Boolean)
    .join(", ");
}

/** The input timing, in HDMI's own terms so not translated. */
function inputTimingText(timing: VideoSourceTimings): string {
  const axis = (
    active: number,
    total: number,
    front: number,
    sync: number,
    positive: boolean,
    back: number,
  ) =>
    `active ${active}, total ${total}\nfront ${front}, sync ${sync} (${positive ? "+" : "-"}), back ${back}`;
  const horizontal = axis(
    timing.horizontalActive,
    timing.horizontalTotal,
    timing.horizontalFrontPorch,
    timing.horizontalSyncWidth,
    timing.horizontalSyncPositive,
    timing.horizontalBackPorch,
  );
  const vertical = axis(
    timing.verticalActive,
    timing.verticalTotal,
    timing.verticalFrontPorch,
    timing.verticalSyncWidth,
    timing.verticalSyncPositive,
    timing.verticalBackPorch,
  );
  return `${(Number(timing.pixelClockHz) / 1e6).toFixed(2)} MHz\nH ${horizontal}\nV ${vertical}`;
}

function InfoRow({
  name,
  value,
  mono,
  nowrap,
  tabular,
}: {
  name: string;
  value?: string;
  mono?: boolean;
  nowrap?: boolean;
  /** For a value that changes while the page is open: digits keep their width. */
  tabular?: boolean;
}) {
  const oneLine = mono || nowrap;
  return (
    <div className="flex items-center justify-between gap-x-3 py-2 text-sm">
      {/* A one-line value keeps its width; the name wraps instead. */}
      <div className={cx("text-slate-600 dark:text-slate-400", { "shrink-0": !oneLine })}>
        {name}
      </div>
      <div className={cx("flex min-w-0 items-center gap-x-1", { "shrink-0": oneLine })}>
        <div
          className={cx("text-right text-black dark:text-white", {
            // Prose may wrap anywhere, and at "\n".
            "font-mono": mono,
            "whitespace-nowrap": oneLine,
            "break-all whitespace-pre-line": !oneLine,
            "tabular-nums": tabular,
          })}
        >
          {value || "--"}
        </div>
      </div>
    </div>
  );
}

const listClass = "divide-y divide-slate-800/10 px-4 py-1 dark:divide-slate-300/20";

/** The device screen's system information page as one plain list, in
 * the same order (leafkvm-gui's rebuild_info_list), then the time,
 * uptime and device ID; below it the live measurements. */
export default function SettingsSystemInfoRoute() {
  const { t } = useTranslation();
  const info = useProperty("systemStaticInfo");
  const device = useProperty("deviceInfo");
  const storage = useProperty("fileStoreSpace");
  const time = useLazyProperty("systemTime", 1000);

  const hardware = !device
    ? undefined
    : device.hardwareVersion
      ? `v${device.hardwareVersion.major}.${device.hardwareVersion.minor}`
      : t("SettingsSystemInfo.Invalid");
  const uptime = time
    ? formatUptime(Number(time.uptimeSecs), n => t("SettingsSystemInfo.Days", { count: n }))
    : undefined;

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsSystemInfo.Title")}
        description={t("SettingsSystemInfo.Description")}
      />

      <GridCard>
        <div className="p-3">
          <HardwareInfoCard />
        </div>
      </GridCard>

      <GridCard>
        <div className={listClass}>
          <InfoRow name={t("SettingsSystemInfo.OS")} value={info?.osName} />
          <InfoRow name={t("SettingsSystemInfo.Kernel")} value={info?.kernelVersion} />
          <InfoRow name={t("SettingsSystemInfo.Hostname")} value={info?.hostname} />
          <InfoRow
            name={t("SettingsSystemInfo.CPU")}
            value={
              info
                ? t("SettingsSystemInfo.CpuCores", {
                    model: info.cpuModelName,
                    n: info.cpuCoresLogical,
                  })
                : undefined
            }
          />
          <InfoRow
            name={t("SettingsSystemInfo.Memory")}
            value={
              info
                ? t("SettingsSystemInfo.Total", { size: formatBytes(Number(info.memTotalBytes)) })
                : undefined
            }
          />
          <InfoRow
            name={t("SettingsSystemInfo.UserStorage")}
            nowrap
            tabular
            value={
              storage
                ? `${t("SettingsSystemInfo.Used", { size: formatBytes(Number(storage.bytesUsed)) })} / ${t("SettingsSystemInfo.Available", { size: formatBytes(Number(storage.bytesFree)) })}`
                : undefined
            }
          />
          <InfoRow name={t("SettingsSystemInfo.Version")} value={device?.softwareVersion} />
          <InfoRow name={t("SettingsSystemInfo.Hardware")} value={hardware} />
          <InfoRow name={t("SettingsSystemInfo.EthMac")} value={info?.ethMac} mono />
          <InfoRow name={t("SettingsSystemInfo.WlanMac")} value={info?.wlanMac} mono />
          <InfoRow name={t("SettingsSystemInfo.Time")} value={time?.localTime} tabular />
          <InfoRow name={t("SettingsSystemInfo.Uptime")} value={uptime} tabular />
          <InfoRow name={t("SettingsSystemInfo.DeviceId")} value={device?.deviceId} mono />
        </div>
      </GridCard>

      <div className="flex flex-col gap-2">
        <h4 className="font-semibold">{t("SettingsSystemInfo.Measurements")}</h4>
        <Measurements />
      </div>

      <SettingsItem
        title={t("SettingsLicenses.Title")}
        description={t("SettingsLicenses.Description")}
      >
        <LinkButton
          size="SM"
          theme="light"
          to="../licenses"
          text={t("SettingsLicenses.ViewButton")}
        />
      </SettingsItem>
    </div>
  );
}

/** Live readings, refreshed every 2 s while the page is mounted. */
function Measurements() {
  const { t } = useTranslation();
  const metrics = useLazyProperty("systemMetrics", 2000);
  const video = useProperty("videoInputState");
  const usb = useProperty("usbState");

  const volts = (mv: number) => `${(mv / 1000).toFixed(2)} V`;
  const audioInput =
    video &&
    (video.audioSampleRateHz
      ? `${video.audioSampleRateHz / 1000} kHz`
      : t("SettingsSystemInfo.AudioNotPresent"));
  const hdmiInput = !video
    ? undefined
    : video.ready
      ? [
          `${video.width}x${video.height} @ ${video.framesPerSecond.toFixed(2)} Hz`,
          video.color && inputColorText(video.color),
        ]
          .filter(Boolean)
          .join("\n")
      : inputStatusText(t, video) || t("SettingsSystemInfo.NoInput");

  return (
    <GridCard>
      <div className={cx(listClass, "tabular-nums")}>
        <InfoRow name={t("SettingsSystemInfo.VideoInput")} value={hdmiInput} />
        {video?.timings && (
          <InfoRow
            name={t("SettingsSystemInfo.VideoTiming")}
            value={inputTimingText(video.timings)}
          />
        )}
        <InfoRow name={t("SettingsSystemInfo.AudioInput")} value={audioInput} />
        <InfoRow name={t("SettingsSystemInfo.UsbState")} value={usbStateText(t, usb?.state)} />
        <InfoRow
          name={t("SettingsSystemInfo.CpuUsage")}
          value={metrics && `${metrics.cpuUsagePercent.toFixed(0)} %`}
        />
        <InfoRow
          name={t("SettingsSystemInfo.CpuLoad")}
          value={
            metrics &&
            [metrics.cpuLoadAvg, metrics.cpuLoadAvg5m, metrics.cpuLoadAvg15m]
              .map(load => load.toFixed(2))
              .join(" / ")
          }
        />
        <InfoRow
          name={t("SettingsSystemInfo.CpuTemperature")}
          value={metrics && `${metrics.cpuTemperatureCelsius.toFixed(1)} °C`}
        />
        <InfoRow
          name={t("SettingsSystemInfo.CpuFrequency")}
          value={metrics && `${metrics.cpuFrequencyMhz.toFixed(0)} MHz`}
        />
        <InfoRow
          name={t("SettingsSystemInfo.DdrBandwidth")}
          value={
            metrics?.ddr &&
            `${((Number(metrics.ddr.readBytesPerSecond) + Number(metrics.ddr.writeBytesPerSecond)) / 1e9).toFixed(2)} / ${(Number(metrics.ddr.peakBytesPerSecond) / 1e9).toFixed(2)} GB/s (${metrics.ddr.bandwidthUsagePercent.toFixed(1)}%)`
          }
        />
        <InfoRow
          name={t("SettingsSystemInfo.DdrClock")}
          value={
            metrics?.ddr &&
            `${(Number(metrics.ddr.frequencyHz) / 1e6).toFixed(0)} MHz / ${metrics.ddr.busWidthBits} bit`
          }
        />
        <InfoRow
          name={t("SettingsSystemInfo.MemoryUsed")}
          value={
            metrics &&
            t("SettingsSystemInfo.UsedOf", {
              used: formatBytes(Number(metrics.memTotalBytes - metrics.memAvailableBytes)),
              total: formatBytes(Number(metrics.memTotalBytes)),
            })
          }
        />
        <InfoRow
          name={t("SettingsSystemInfo.SupplyVoltage")}
          value={metrics && volts(metrics.supplyVoltageMv)}
        />
        <InfoRow name={t("SettingsSystemInfo.Hdmi5v")} value={metrics && volts(metrics.hdmi5vMv)} />
        <InfoRow
          name={t("SettingsSystemInfo.Usb1Current")}
          value={metrics && `${metrics.usb1CurrentMa} mA`}
        />
        <InfoRow
          name={t("SettingsSystemInfo.Usb2Current")}
          value={metrics && `${metrics.usb2CurrentMa} mA`}
        />
      </div>
    </GridCard>
  );
}
