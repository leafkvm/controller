import { useEffect, useState } from "react";

import { requestValue, useKvmConnection } from "@/hooks/useKvmClient";

const POLL_MS = 1000;

/** The round trip of the peer connection's selected ICE candidate pair. */
async function webRtcRoundTripMs(pc: RTCPeerConnection): Promise<number | null> {
  const stats = await pc.getStats();
  let selectedId: string | undefined;
  stats.forEach(report => {
    if (report.type === "transport") selectedId ??= report.selectedCandidatePairId;
  });
  let seconds: number | undefined;
  stats.forEach(report => {
    if (report.type !== "candidate-pair") return;
    if (selectedId ? report.id === selectedId : report.nominated) {
      seconds ??= report.currentRoundTripTime;
    }
  });
  return seconds === undefined ? null : seconds * 1000;
}

/**
 * Round-trip latency to the device in milliseconds; null until measured.
 *
 * Both transports time a request: `request_property` is answered to this
 * client alone and only reads the property registry. A request still
 * unanswered raises the value as it waits, so a stalled link shows up before
 * the connection is declared lost.
 *
 * On a healthy WebRTC link the value comes from `getStats()` instead, which
 * excludes server and browser scheduling time. It cannot detect a stall by
 * itself: it keeps the last measurement when packets stop arriving. A browser
 * cannot see WebSocket ping frames, so that transport shows the request time,
 * as does a browser whose `getStats()` has no round trip.
 */
export function useConnectionLatency(enabled = true): number | null {
  const client = useKvmConnection(state => state.client);
  const connected = useKvmConnection(state => state.status === "connected");
  const [latency, setLatency] = useState<number | null>(null);

  useEffect(() => {
    if (!enabled || !client || !connected) return;
    const pc = client.peerConnection;
    let cancelled = false;
    let probeStart: number | null = null;
    // Firefox may report no round trip in getStats().
    let statsReportRtt = false;

    const poll = () => {
      if (probeStart !== null) {
        const waited = performance.now() - probeStart;
        setLatency(current => Math.max(current ?? 0, waited));
        return;
      }
      const start = performance.now();
      probeStart = start;
      void requestValue(
        {
          case: "requestProperty",
          value: { property: { case: "name", value: "video_input_state" } },
        },
        "requestProperty",
        { quiet: true },
      ).then(outcome => {
        probeStart = null;
        if (!cancelled && !statsReportRtt && outcome.ok) setLatency(performance.now() - start);
      });
      if (pc) {
        void webRtcRoundTripMs(pc).then(ms => {
          if (ms === null) return;
          statsReportRtt = true;
          if (!cancelled) setLatency(ms);
        });
      }
    };

    poll();
    const timer = setInterval(poll, POLL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
      setLatency(null);
    };
  }, [enabled, client, connected]);

  return latency;
}
