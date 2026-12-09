// WebRTC transport: signaling via the standalone JSON API
// (POST /api/webrtc/offer, /api/webrtc/candidate), then the "rpc" data
// channel speaks the session protocol and recvonly m-lines carry media.
//
// The offer carries every codec this browser decodes (Chrome's default
// offer does); which one the server streams follows the shared server configuration. A codec switch
// needs no renegotiation: both payload types are negotiated, and the
// receiver follows the PT of each packet.
//
// Data channel framing (mirror of server webrtc.rs): every SCTP message is
// one flag byte (bit0 = last fragment) plus up to 15 KiB of payload;
// encoded protocol messages are fragmented because cross-browser SCTP caps
// messages around 16 KiB. Both directions.
//
// Chroma444 uses the same single native video decoder and track. Signaling
// advertises reconstruction capability; chroma444.ts reads carrier planes
// with MediaStreamTrackProcessor and draws the original-size image.

import { RpcError } from "./errors";
import { authenticatedFetch } from "./authenticated-http";
import { Chroma444Sink, chroma444Supported, pumpWebRtcTrack } from "./chroma444";
import { encodeInput, type InputSender } from "./input";
import { httpUrl, type MediaSession, type MessageChannel } from "./transport";

const FRAGMENT_BYTES = 15 * 1024;
const FRAG_LAST = 0x01;

export interface WebRtcConnection {
  transport: MessageChannel;
  /** The live peer connection, for `getStats()` (the connection-stats
   * sidebar). Owned by the transport — do not close it directly. */
  pc: RTCPeerConnection;
  /** Present when video or audio was requested: the receiving tracks,
   * ready to attach — frames start once the server's encoder feeds them. */
  media: MediaSession | null;
  /** Opens the dedicated input* data channels (see openInputChannels). */
  openChannel(label: "terminal" | "hid", signal?: AbortSignal): Promise<MessageChannel>;
  openInput(onClose?: (reason: string) => void): Promise<InputSender>;
}

export interface WebRtcMediaOptions {
  video: boolean;
  audio: boolean;
}

/** Offer/answer, ICE, and channel-open, all awaited — resolves once the
 * "rpc" channel is usable. Media m-lines must be chosen here: the server
 * never renegotiates. */
export async function connectWebRtc(
  baseUrl: string,
  token: string,
  media: WebRtcMediaOptions,
  signal?: AbortSignal,
): Promise<WebRtcConnection> {
  // No STUN: the server answers with host candidates for every device IP
  // (plus the configured extra endpoint) and we trickle ours to it.
  signal?.throwIfAborted();
  const pc = new RTCPeerConnection();
  const controller = new AbortController();
  const abort = () => {
    controller.abort();
    pc.close();
  };
  const deadline = setTimeout(abort, 15_000);
  signal?.addEventListener("abort", abort, { once: true });
  try {
    const channel = pc.createDataChannel("rpc"); // ordered + reliable default
    channel.binaryType = "arraybuffer";

    const headers = {
      "Content-Type": "application/json",
    };
    // Signaling POST; a non-2xx answer becomes an RpcError.
    const post = async (path: string, body: unknown): Promise<Response> => {
      const response = await authenticatedFetch(baseUrl, token, httpUrl(baseUrl, path), {
        method: "POST",
        headers,
        body: JSON.stringify(body),
        signal: controller.signal,
      });
      if (!response.ok) throw await RpcError.fromHttp(response);
      return response;
    };

    // Read by the candidate handler before the offer answer sets it.
    let connectionId: string | undefined = undefined;
    const pendingCandidates: string[] = [];
    const sendCandidate = (candidate: string) => {
      post("/api/webrtc/candidate", { connection_id: connectionId, candidate }).catch(e => {
        if (!controller.signal.aborted) console.warn("failed to send ICE candidate", e);
      });
    };
    // Firefox can finish gathering while the offer POST is in flight.
    // Listen before setLocalDescription and retain candidates until we
    // have the server connection ID; the answer carries its candidates.
    pc.onicecandidate = ({ candidate }) => {
      if (!candidate?.candidate || controller.signal.aborted) return;
      if (connectionId) sendCandidate(candidate.candidate);
      else pendingCandidates.push(candidate.candidate);
    };
    controller.signal.addEventListener(
      "abort",
      () => {
        pc.onicecandidate = null;
        pendingCandidates.length = 0;
      },
      { once: true },
    );

    const chroma444 = media.video && chroma444Supported("webrtc");
    // One video track for ordinary 420 or a packed 444 carrier.
    const videoTransceivers = media.video
      ? [pc.addTransceiver("video", { direction: "recvonly" })]
      : [];
    if (media.audio) pc.addTransceiver("audio", { direction: "recvonly" });
    // Minimize playout buffering for the reconstruction canvas.
    if (chroma444) for (const t of videoTransceivers) t.receiver.jitterBufferTarget = 0;

    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);

    const offerResponse = await post("/api/webrtc/offer", {
      offer_sdp: offer.sdp,
      supports_chroma444: chroma444,
    });
    const { connection_id, answer_sdp } = (await offerResponse.json()) as {
      connection_id: string;
      answer_sdp: string;
    };
    controller.signal.throwIfAborted();
    connectionId = connection_id;
    for (const candidate of pendingCandidates.splice(0)) sendCandidate(candidate);
    await pc.setRemoteDescription({ type: "answer", sdp: answer_sdp });

    const transport = bridgeChannel(pc, channel, true);
    await new Promise<void>((resolve, reject) => {
      const cleanup = () => {
        controller.signal.removeEventListener("abort", cancelled);
        pc.removeEventListener("connectionstatechange", stateChanged);
        channel.removeEventListener("close", channelClosed);
        channel.removeEventListener("error", channelFailed);
        channel.onopen = null;
      };
      const failed = (reason: string) => {
        cleanup();
        reject(new Error(reason));
      };
      const cancelled = () => failed("WebRTC connection cancelled or timed out");
      const stateChanged = () => {
        if (pc.connectionState === "failed" || pc.connectionState === "closed") {
          failed("peer connection failed");
        }
      };
      const channelClosed = () => failed("rpc channel closed while connecting");
      const channelFailed = () => failed("rpc channel failed while connecting");
      channel.onopen = () => {
        cleanup();
        resolve();
      };
      controller.signal.addEventListener("abort", cancelled, { once: true });
      pc.addEventListener("connectionstatechange", stateChanged);
      channel.addEventListener("close", channelClosed);
      channel.addEventListener("error", channelFailed);
      if (controller.signal.aborted) cancelled();
      else if (channel.readyState === "open") channel.onopen(new Event("open"));
      else stateChanged();
    });

    return {
      transport,
      pc,
      media: media.video || media.audio ? trackMedia(pc, videoTransceivers, chroma444) : null,
      openInput: onClose => openInputChannels(pc, onClose),
      openChannel: (label, signal) => openMessageChannel(pc, label, signal),
    };
  } catch (error) {
    controller.abort();
    pc.close();
    throw error;
  } finally {
    clearTimeout(deadline);
    signal?.removeEventListener("abort", abort);
  }
}

/** The HID pipe over WebRTC (proto.proto Envelopes): client-created data
 * channels whose label starts with "input", each SCTP message one raw
 * encoded ClientMessage — NO fragment flag byte, reports are tiny.
 * Keyboard + relative mouse + wheel go reliable-ordered; absolute mouse
 * goes unordered/no-retransmit (stale positions are better lost than
 * replayed). Channels open in-band, no renegotiation needed. */
async function openInputChannels(
  pc: RTCPeerConnection,
  onClose?: (reason: string) => void,
): Promise<InputSender> {
  const reliable = pc.createDataChannel("input-reliable");
  const lossy = pc.createDataChannel("input-abs", { ordered: false, maxRetransmits: 0 });

  try {
    await Promise.all(
      [reliable, lossy].map(
        channel =>
          new Promise<void>((resolve, reject) => {
            const cleanup = () => {
              clearTimeout(timer);
              channel.onopen = channel.onclose = channel.onerror = null;
            };
            const fail = (reason: string) => {
              cleanup();
              reject(new Error(reason));
            };
            const timer = setTimeout(() => fail("input channel opening timed out"), 15_000);
            channel.onopen = () => {
              cleanup();
              resolve();
            };
            channel.onclose = () => fail("input channel closed while connecting");
            channel.onerror = () => fail("input channel failed while connecting");
          }),
      ),
    );
  } catch (error) {
    reliable.close();
    lossy.close();
    throw error;
  }

  let closed = false;
  const notifyClose = (reason: string) => {
    if (!closed) {
      closed = true;
      onClose?.(reason);
    }
  };
  reliable.onclose = () => notifyClose("input channel closed");
  lossy.onclose = () => notifyClose("input channel closed");

  return {
    send: report => {
      const channel = report.case === "absMouse" ? lossy : reliable;
      if (!closed && channel.readyState === "open") {
        try {
          channel.send(encodeInput(report) as Uint8Array<ArrayBuffer>);
        } catch {
          notifyClose("input channel send failed");
        }
      }
    },
    close: () => {
      closed = true; // deliberate close: don't report it back
      reliable.close();
      lossy.close();
    },
  };
}

/** Open an independent channel on an existing peer; closing it must not
 * close RPC, input or media. Attach the adapter before waiting for open. */
async function openMessageChannel(
  pc: RTCPeerConnection,
  label: "terminal" | "hid",
  signal?: AbortSignal,
): Promise<MessageChannel> {
  signal?.throwIfAborted();
  const channel = pc.createDataChannel(label);
  const transport = bridgeChannel(pc, channel);
  try {
    await new Promise<void>((resolve, reject) => {
      const cleanup = () => {
        clearTimeout(timer);
        signal?.removeEventListener("abort", aborted);
        channel.removeEventListener("open", opened);
        channel.removeEventListener("close", failed);
        channel.removeEventListener("error", failed);
      };
      const failed = () => {
        cleanup();
        reject(new Error(`${label} channel could not open (check access tier)`));
      };
      const aborted = () => {
        cleanup();
        reject(new Error("channel opening cancelled"));
      };
      const opened = () => {
        cleanup();
        resolve();
      };
      const timer = setTimeout(failed, 15_000);
      signal?.addEventListener("abort", aborted, { once: true });
      channel.addEventListener("open", opened);
      channel.addEventListener("close", failed);
      channel.addEventListener("error", failed);
      if (signal?.aborted) aborted();
      else if (channel.readyState === "open") opened();
      else if (transport.closed) failed();
    });
    return transport;
  } catch (error) {
    transport.close();
    throw error;
  }
}

/** Fragmentation and bounded send buffering belong to the RTC adapter,
 * regardless of which application protocol the channel carries. */
function bridgeChannel(
  pc: RTCPeerConnection,
  channel: RTCDataChannel,
  ownsPeer = false,
): MessageChannel {
  channel.binaryType = "arraybuffer";
  let reassembly: Uint8Array[] = [];
  let receivedBytes = 0;
  let closed = false;
  const queue: { frame: Uint8Array; offset: number }[] = [];
  let queuedBytes = 0;
  let disconnectTimer: ReturnType<typeof setTimeout> | undefined;
  const finish = (reason?: string) => {
    if (closed) return;
    closed = true;
    clearTimeout(disconnectTimer);
    pc.removeEventListener("connectionstatechange", stateChanged);
    pc.removeEventListener("iceconnectionstatechange", stateChanged);
    channel.onmessage = channel.onclose = channel.onerror = channel.onbufferedamountlow = null;
    reassembly = [];
    queue.length = 0;
    channel.close();
    if (ownsPeer) pc.close();
    if (reason) transport.onClose?.(reason);
  };
  const flush = () => {
    if (closed) return;
    try {
      while (queue.length && channel.bufferedAmount < 128 * 1024) {
        const entry = queue[0];
        const chunk = entry.frame.subarray(entry.offset, entry.offset + FRAGMENT_BYTES);
        entry.offset += chunk.length;
        const last = entry.offset >= entry.frame.length;
        const fragment = new Uint8Array(1 + chunk.length);
        fragment[0] = last ? FRAG_LAST : 0;
        fragment.set(chunk, 1);
        channel.send(fragment);
        if (last) {
          queue.shift();
          queuedBytes -= entry.frame.length;
        }
      }
    } catch {
      finish("channel send failed");
    }
  };
  channel.bufferedAmountLowThreshold = 64 * 1024;
  channel.onbufferedamountlow = flush;
  const transport: MessageChannel = {
    kind: "webrtc",
    get closed() {
      return closed;
    },
    send: frame => {
      if (closed || channel.readyState !== "open") throw new Error("channel closed");
      if (
        frame.length > 1024 * 1024 ||
        queuedBytes + channel.bufferedAmount + frame.length > 4 * 1024 * 1024
      ) {
        finish("channel send buffer exceeded");
        throw new Error("channel send buffer exceeded");
      }
      queue.push({ frame: frame.slice(), offset: 0 });
      queuedBytes += frame.length;
      flush();
      if (closed) throw new Error("channel send failed");
    },
    close: () => finish(),
    onFrame: null,
    onClose: null,
  };
  channel.onmessage = event => {
    const data = new Uint8Array(event.data as ArrayBuffer);
    if (!data.length || data[0] & ~FRAG_LAST) {
      finish("invalid channel fragment");
      return;
    }
    receivedBytes += data.length - 1;
    // Server responses can include screenshots much larger than requests.
    if (receivedBytes > 64 * 1024 * 1024) {
      finish("channel message too large");
      return;
    }
    reassembly.push(data.subarray(1));
    if (data[0] & FRAG_LAST) {
      const parts = reassembly;
      reassembly = [];
      receivedBytes = 0;
      transport.onFrame?.(concat(parts));
    }
  };
  channel.onclose = () => finish("channel closed (check access tier if opening)");
  channel.onerror = () => finish("channel failed");
  const stateChanged = () => {
    if (closed) return;
    if (pc.connectionState === "failed" || pc.iceConnectionState === "failed") {
      finish("peer connection failed");
    } else if (pc.connectionState === "closed" || pc.iceConnectionState === "closed") {
      finish("peer connection closed");
    } else if (pc.connectionState === "disconnected" || pc.iceConnectionState === "disconnected") {
      disconnectTimer ??= setTimeout(() => finish("peer connection disconnected"), 3000);
    } else {
      clearTimeout(disconnectTimer);
      disconnectTimer = undefined;
    }
  };
  pc.addEventListener("connectionstatechange", stateChanged);
  pc.addEventListener("iceconnectionstatechange", stateChanged);
  return transport;
}

function concat(parts: Uint8Array[]): Uint8Array {
  if (parts.length === 1) return parts[0];
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

/** The receiving tracks as a MediaSession. Receivers exist as soon as the
 * SDP round-trip is done; their tracks unmute when RTP starts. `stream`
 * carries main video + audio; a Chroma444 aux track only feeds the sink. */
function trackMedia(
  pc: RTCPeerConnection,
  video: RTCRtpTransceiver[],
  supports444: boolean,
): MediaSession {
  const [main] = video.map(t => t.receiver.track);
  const audio = pc
    .getTransceivers()
    .filter(t => t.receiver.track.kind === "audio")
    .map(t => t.receiver.track);
  const stream = new MediaStream([...(main ? [main] : []), ...audio]);
  let chroma444: Chroma444Sink | null = null;
  if (main && supports444) {
    chroma444 = new Chroma444Sink();
    pumpWebRtcTrack(chroma444, main);
  }
  return {
    stream,
    chroma444,
    stats: () => {
      const out: Record<string, string | number> = { connection: pc.connectionState };
      for (const track of stream.getTracks()) {
        out[track.kind] = track.muted ? "muted (no RTP yet)" : "live";
      }
      if (chroma444) {
        const c = chroma444.counters;
        out.chroma444 = `${chroma444.isActive ? "on" : "off"} (${c.frames} frames, ${c.dropped} dropped, ${c.renderMs.toFixed(1)} ms)`;
      }
      return out;
    },
    // The tracks close with the peer connection (transport.close()).
    stop: () => {
      chroma444?.close();
      stream.getTracks().forEach(t => t.stop());
    },
  };
}
