import { useEffect, useRef } from "react";
import { useInterval } from "usehooks-ts";
import { useTranslation } from "react-i18next";

import SidebarHeader from "@/components/SidebarHeader";
import { cx } from "@/tv";
import { useRTCStore, useUiStore } from "@/hooks/stores";
import { useConnectionLatency } from "@/hooks/useConnectionLatency";
import { AutoBitrateState } from "@/api/gen/video_pb";
import { useLazyProperty, useProperty } from "@/hooks/useProperty";
import { useKvmConnection } from "@/hooks/useKvmClient";
import { formatters, someIterable } from "@/utils";

import { createChartArray, Metric } from "../Metric";
import { SettingsSectionHeader } from "../SettingsSectionHeader";

function AutoBitrateMetric({
  fallbackTargetKbps,
  ceilingKbps,
}: {
  fallbackTargetKbps: number;
  ceilingKbps: number;
}) {
  const { t } = useTranslation();
  const status = useLazyProperty("autoBitrateStatus", 1000);
  const autoBitrateStats = useRTCStore(state => state.autoBitrateStats);
  const appendAutoBitrateStats = useRTCStore(state => state.appendAutoBitrateStats);

  useEffect(() => {
    if (!status || status.targetBitrateKbps <= 0) return;
    appendAutoBitrateStats({
      timestamp: Date.now(),
      targetKbps: status.targetBitrateKbps,
    });
  }, [status, appendAutoBitrateStats]);

  const targetKbps = status?.targetBitrateKbps || fallbackTargetKbps;
  const estimatedKbps = status?.estimatedBitrateKbps ?? 0;
  const state = status?.state ?? AutoBitrateState.UNSPECIFIED;

  return (
    <div className="space-y-3">
      <Metric
        title={t("ConnectionStats.AutoBitrate.Title")}
        badge={
          state === AutoBitrateState.CONGESTED
            ? t("ConnectionStats.AutoBitrate.State.Congested")
            : state === AutoBitrateState.AT_CEILING
              ? t("ConnectionStats.AutoBitrate.State.AtCeiling")
              : state === AutoBitrateState.PROBING
                ? t("ConnectionStats.AutoBitrate.State.Probing")
                : state === AutoBitrateState.ADAPTING
                  ? t("ConnectionStats.AutoBitrate.State.Adapting")
                  : undefined
        }
        badgeTheme={
          state === AutoBitrateState.CONGESTED
            ? "danger"
            : state === AutoBitrateState.AT_CEILING
              ? "primary"
              : "light"
        }
        description={
          estimatedKbps > 0
            ? t("ConnectionStats.AutoBitrate.DescriptionWithEstimate", {
                target: formatters.kbps(targetKbps),
                estimate: formatters.kbps(estimatedKbps),
              })
            : t("ConnectionStats.AutoBitrate.Description", {
                target: formatters.kbps(targetKbps),
              })
        }
        stream={autoBitrateStats}
        metric="targetKbps"
        supported
        domain={[0, Math.max(2000, ceilingKbps)]}
        unit={t("ConnectionStats.Unit.Kbps")}
      />
    </div>
  );
}

export default function ConnectionStatsSidebar({
  variant = "sidebar",
}: {
  variant?: "sidebar" | "sheet";
}) {
  const { t } = useTranslation();
  const { setSidebarView } = useUiStore();
  const streamInfo = useProperty("streamInfo");
  const encoderConfig = useProperty("encoderConfig");
  const {
    inboundRtpStats: inboundVideoRtpStats,
    appendInboundRtpStats: appendInboundVideoRtpStats,
    candidatePairStats: iceCandidatePairStats,
    appendCandidatePairStats,
    wsStats,
    appendWsStats,
  } = useRTCStore();

  const client = useKvmConnection(state => state.client);
  const peerConnection = client?.peerConnection ?? null;
  const isWebSocket = client?.kind === "websocket";

  const wsLatency = useConnectionLatency(isWebSocket);

  const prevWsSample = useRef<{ frames: number; dropped: number; timeMs: number } | null>(null);
  useEffect(() => {
    prevWsSample.current = null;
  }, [client]);

  const autoBitrateActive = Boolean(streamInfo?.autoBitrate && streamInfo.codec !== undefined);

  useInterval(function collectStats() {
    if (peerConnection) {
      (async () => {
        const stats = await peerConnection.getStats();

        stats.forEach(report => {
          if (report.type === "inbound-rtp" && report.kind === "video") {
            appendInboundVideoRtpStats(report);
          } else if (report.type === "candidate-pair" && report.nominated) {
            appendCandidatePairStats(report);
          }
        });
      })();
      return;
    }

    if (!isWebSocket || !client) return;

    const now = Date.now();
    const mediaStats = client.media?.stats();
    let framesPerSecond: number | undefined;
    let frameDropRate: number | undefined;
    let jitterMs: number | undefined;
    let decodeDelayMs: number | undefined;

    if (mediaStats) {
      const frames = Number(mediaStats.videoFrames);
      const dropped =
        (Number(mediaStats.droppedByServer) || 0) + (Number(mediaStats.decodeErrors) || 0);
      if (Number.isFinite(frames)) {
        const prev = prevWsSample.current;
        if (!prev) {
          prevWsSample.current = { frames, dropped, timeMs: now };
        } else {
          const dtSec = (now - prev.timeMs) / 1000;
          if (dtSec >= 0.9) {
            const df = frames - prev.frames;
            const dd = dropped - prev.dropped;
            if (df >= 0) {
              framesPerSecond = Math.round(df / dtSec);
              const lost = Math.max(0, dd);
              const total = df + lost;
              frameDropRate = total > 0 ? Math.round((lost / total) * 1000) / 10 : 0;
            }
            prevWsSample.current = { frames, dropped, timeMs: now };
          }
        }
      }
      const rawJitter = Number(mediaStats.jitterMs);
      if (Number.isFinite(rawJitter)) jitterMs = Math.round(rawJitter);
      const rawDecodeDelay = Number(mediaStats.decodeDelayMs);
      if (Number.isFinite(rawDecodeDelay)) decodeDelayMs = Math.round(rawDecodeDelay);
    }

    const roundTripTimeMs = wsLatency !== null ? Math.round(wsLatency) : undefined;
    if (
      roundTripTimeMs !== undefined ||
      jitterMs !== undefined ||
      decodeDelayMs !== undefined ||
      frameDropRate !== undefined ||
      framesPerSecond !== undefined
    ) {
      appendWsStats({
        timestamp: now,
        ...(roundTripTimeMs !== undefined ? { roundTripTimeMs } : {}),
        ...(jitterMs !== undefined ? { jitterMs } : {}),
        ...(decodeDelayMs !== undefined ? { decodeDelayMs } : {}),
        ...(frameDropRate !== undefined ? { frameDropRate } : {}),
        ...(framesPerSecond !== undefined ? { framesPerSecond } : {}),
      });
    }
  }, 500);

  const jitterBufferDelay = createChartArray(inboundVideoRtpStats, "jitterBufferDelay");
  const jitterBufferEmittedCount = createChartArray(
    inboundVideoRtpStats,
    "jitterBufferEmittedCount",
  );

  const jitterBufferAvgDelayData = jitterBufferDelay.map((d, idx) => {
    if (idx === 0) return { date: d.date, metric: null };
    const prevDelay = jitterBufferDelay[idx - 1]?.metric as number | null | undefined;
    const currDelay = d.metric as number | null | undefined;
    const prevCountEmitted =
      (jitterBufferEmittedCount[idx - 1]?.metric as number | null | undefined) ?? null;
    const currCountEmitted =
      (jitterBufferEmittedCount[idx]?.metric as number | null | undefined) ?? null;

    if (
      prevDelay == null ||
      currDelay == null ||
      prevCountEmitted == null ||
      currCountEmitted == null
    ) {
      return { date: d.date, metric: null };
    }

    const deltaDelay = currDelay - prevDelay;
    const deltaEmitted = currCountEmitted - prevCountEmitted;

    // Guard counter resets or no emitted frames
    if (deltaDelay < 0 || deltaEmitted <= 0) {
      return { date: d.date, metric: null };
    }

    const valueMs = Math.round((deltaDelay / deltaEmitted) * 1000);
    return { date: d.date, metric: valueMs };
  });

  const packetsLostSeries = createChartArray(inboundVideoRtpStats, "packetsLost");
  const packetsReceivedSeries = createChartArray(inboundVideoRtpStats, "packetsReceived");

  const packetLossRateData = packetsLostSeries.map((d, idx) => {
    if (idx === 0) return { date: d.date, metric: null };
    const prevLost = packetsLostSeries[idx - 1]?.metric as number | null | undefined;
    const currLost = d.metric as number | null | undefined;
    const prevRecv = (packetsReceivedSeries[idx - 1]?.metric as number | null | undefined) ?? null;
    const currRecv = (packetsReceivedSeries[idx]?.metric as number | null | undefined) ?? null;

    if (prevLost == null || currLost == null || prevRecv == null || currRecv == null) {
      return { date: d.date, metric: null };
    }

    const deltaRecv = currRecv - prevRecv;
    if (deltaRecv < 0) return { date: d.date, metric: null };

    const deltaLost = Math.max(0, currLost - prevLost);
    const total = deltaRecv + deltaLost;
    const rate = total > 0 ? Math.round((deltaLost / total) * 1000) / 10 : 0;
    return { date: d.date, metric: rate };
  });

  return (
    <div
      className={cx("grid h-full grid-rows-(--grid-headerBody) bg-white dark:bg-slate-900", {
        "shadow-xs": variant === "sidebar",
        "max-h-[80vh] rounded-t-2xl border border-b-0 border-slate-800/20 shadow-2xl dark:border-slate-300/20":
          variant === "sheet",
      })}
    >
      <SidebarHeader title={t("Connection Stats")} setSidebarView={setSidebarView} />
      <div className="h-full space-y-4 overflow-y-auto bg-white px-4 py-2 pb-[max(2rem,env(safe-area-inset-bottom))] dark:bg-slate-900">
        <div className="space-y-4">
          <div className="space-y-8">
            {/* Connection Group */}
            <div className="space-y-3">
              <SettingsSectionHeader
                title={t("ConnectionStats.Connection.Title")}
                description={t("ConnectionStats.Connection.Description")}
              />
              {isWebSocket ? (
                <Metric
                  title={t("ConnectionStats.RoundTripTime.Title")}
                  description={t("ConnectionStats.RoundTripTime.WebSocketDescription")}
                  stream={wsStats}
                  metric="roundTripTimeMs"
                  supported
                  domain={[0, 600]}
                  unit={t("ConnectionStats.Unit.Milliseconds")}
                />
              ) : (
                <Metric
                  title={t("ConnectionStats.RoundTripTime.Title")}
                  description={t("ConnectionStats.RoundTripTime.Description")}
                  stream={iceCandidatePairStats}
                  metric="currentRoundTripTime"
                  map={x => ({
                    date: x.date,
                    metric: x.metric != null ? Math.round(x.metric * 1000) : null,
                  })}
                  domain={[0, 600]}
                  unit={t("ConnectionStats.Unit.Milliseconds")}
                />
              )}
            </div>

            {/* Auto Bitrate Group */}
            {autoBitrateActive && streamInfo && (
              <AutoBitrateMetric
                fallbackTargetKbps={streamInfo.bitrateKbps}
                ceilingKbps={encoderConfig?.bitrateKbps ?? streamInfo.bitrateKbps}
              />
            )}

            {/* Video Group */}
            <div className="space-y-3">
              <SettingsSectionHeader
                title={t("ConnectionStats.Video.Title")}
                description={t("ConnectionStats.Video.Description")}
              />

              {streamInfo?.codec !== undefined && (
                <p className="text-sm text-slate-700 dark:text-slate-300">
                  {t("ConnectionStats.GradualRefresh")}:{" "}
                  {t(streamInfo.intraRefresh ? "Common.On" : "Common.Off")}
                </p>
              )}

              {isWebSocket ? (
                <>
                  {/* Frame Arrival Jitter */}
                  <Metric
                    title={t("ConnectionStats.NetworkStability.Title")}
                    badge={t("ConnectionStats.NetworkStability.Badge")}
                    badgeTheme="light"
                    description={t("ConnectionStats.NetworkStability.WebSocketDescription")}
                    stream={wsStats}
                    metric="jitterMs"
                    supported
                    domain={[0, 10]}
                    unit={t("ConnectionStats.Unit.Milliseconds")}
                  />

                  {/* Decode Delay */}
                  <Metric
                    title={t("ConnectionStats.PlaybackDelay.Title")}
                    description={t("ConnectionStats.PlaybackDelay.WebSocketDescription")}
                    badge={t("ConnectionStats.PlaybackDelay.DecodeBadge")}
                    badgeTheme="light"
                    stream={wsStats}
                    metric="decodeDelayMs"
                    supported
                    domain={[0, 30]}
                    unit={t("ConnectionStats.Unit.Milliseconds")}
                  />

                  {/* Frame Drop Rate */}
                  <Metric
                    title={t("ConnectionStats.FramesDropped.Title")}
                    description={t("ConnectionStats.FramesDropped.Description")}
                    stream={wsStats}
                    metric="frameDropRate"
                    supported
                    domain={[0, 10]}
                    unit={t("ConnectionStats.Unit.Percent")}
                  />

                  {/* Frames Per Second */}
                  <Metric
                    title={t("ConnectionStats.FramesPerSecond.Title")}
                    description={t("ConnectionStats.FramesPerSecond.Description")}
                    stream={wsStats}
                    metric="framesPerSecond"
                    supported
                    domain={[0, 80]}
                    unit={t("ConnectionStats.Unit.Fps")}
                  />
                </>
              ) : (
                <>
                  {/* RTP Jitter */}
                  <Metric
                    title={t("ConnectionStats.NetworkStability.Title")}
                    badge={t("ConnectionStats.NetworkStability.Badge")}
                    badgeTheme="light"
                    description={t("ConnectionStats.NetworkStability.Description")}
                    stream={inboundVideoRtpStats}
                    metric="jitter"
                    map={x => ({
                      date: x.date,
                      metric: x.metric != null ? Math.round(x.metric * 1000) : null,
                    })}
                    domain={[0, 10]}
                    unit={t("ConnectionStats.Unit.Milliseconds")}
                  />

                  {/* Playback Delay */}
                  <Metric
                    title={t("ConnectionStats.PlaybackDelay.Title")}
                    description={t("ConnectionStats.PlaybackDelay.Description")}
                    badge={t("ConnectionStats.PlaybackDelay.Badge")}
                    badgeTheme="light"
                    data={jitterBufferAvgDelayData}
                    gate={inboundVideoRtpStats}
                    supported={
                      someIterable(inboundVideoRtpStats, ([, x]) => x.jitterBufferDelay != null) &&
                      someIterable(
                        inboundVideoRtpStats,
                        ([, x]) => x.jitterBufferEmittedCount != null,
                      )
                    }
                    domain={[0, 30]}
                    unit={t("ConnectionStats.Unit.Milliseconds")}
                  />

                  {/* Packet Loss Rate */}
                  <Metric
                    title={t("ConnectionStats.PacketsLost.Title")}
                    description={t("ConnectionStats.PacketsLost.Description")}
                    data={packetLossRateData}
                    gate={inboundVideoRtpStats}
                    supported={someIterable(
                      inboundVideoRtpStats,
                      ([, x]) => x.packetsLost != null && x.packetsReceived != null,
                    )}
                    domain={[0, 10]}
                    unit={t("ConnectionStats.Unit.Percent")}
                  />

                  {/* Frames Per Second */}
                  <Metric
                    title={t("ConnectionStats.FramesPerSecond.Title")}
                    description={t("ConnectionStats.FramesPerSecond.Description")}
                    stream={inboundVideoRtpStats}
                    metric="framesPerSecond"
                    domain={[0, 80]}
                    unit={t("ConnectionStats.Unit.Fps")}
                  />
                </>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
