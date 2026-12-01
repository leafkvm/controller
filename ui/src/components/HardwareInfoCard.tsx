import { useLazyProperty } from "@/hooks/useProperty";

function clamp01(v: number): number {
  if (!Number.isFinite(v)) return 0;
  return Math.max(0, Math.min(1, v));
}

interface BarProps {
  value: number;
  name: string;
  reading: string;
  barClass: string;
}

// Name left-aligned, reading right-aligned.
function Label({ name, reading }: { name: string; reading: string }) {
  return (
    <div className="flex justify-between gap-1 text-xs leading-none tabular-nums text-slate-700 dark:text-slate-200">
      <span>{name}</span>
      <span>{reading}</span>
    </div>
  );
}

function RowMetric({ value, name, reading, barClass }: BarProps) {
  return (
    <div className="grid grid-cols-[84px_1fr] items-center gap-3">
      <Label name={name} reading={reading} />
      <div className="h-1.5 w-full overflow-hidden bg-slate-200 dark:bg-slate-700">
        <div className={`h-full ${barClass}`} style={{ width: `${clamp01(value) * 100}%` }} />
      </div>
    </div>
  );
}

export default function HardwareInfoCard() {
  // `system_metrics` is one of the five [lazy] properties: it is never
  // pushed unasked, so this 2 s `request_property` cadence is the one
  // poll the new protocol keeps. `useLazyProperty` re-arms it on every
  // reconnect and stops when the card unmounts.
  const metrics = useLazyProperty("systemMetrics", 2000);

  const cpuUsage = metrics?.cpuUsagePercent ?? 0;
  const cpuTemp = metrics?.cpuTemperatureCelsius ?? 0;
  const voltage = metrics ? metrics.supplyVoltageMv / 1000 : 0;
  const memTotal = metrics ? Number(metrics.memTotalBytes) : 0;
  const ramUsage =
    metrics && memTotal > 0 ? (memTotal - Number(metrics.memAvailableBytes)) / memTotal : 0;
  const metricItems = [
    {
      value: cpuUsage / 100,
      name: "CPU",
      reading: metrics ? `${cpuUsage.toFixed(0)}%` : "--",
      barClass: "bg-gradient-to-r from-red-300 to-red-600",
    },
    {
      value: cpuTemp / 100,
      name: "TMP",
      reading: metrics ? `${cpuTemp.toFixed(0)}°C` : "--",
      barClass: "bg-gradient-to-r from-orange-300 to-orange-500",
    },
    {
      value: (voltage - 4.0) / 1.3,
      name: "PWR",
      reading: metrics ? `${voltage.toFixed(2)}V` : "--",
      barClass: "bg-gradient-to-r from-blue-300 to-indigo-500",
    },
    {
      value: ramUsage,
      name: "RAM",
      reading: metrics ? `${(ramUsage * 100).toFixed(0)}%` : "--",
      barClass: "bg-gradient-to-r from-green-300 to-green-500",
    },
  ];

  return (
    <div className="flex w-full flex-col gap-y-2">
      {metricItems.map(item => (
        <RowMetric key={item.name} {...item} />
      ))}
    </div>
  );
}
