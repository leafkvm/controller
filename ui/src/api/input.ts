// Dedicated fire-and-forget HID pipe (proto.proto "Envelopes"): reports
// ride in ClientMessage.input but stay off the subscribed request/property
// session so they never queue behind bursts or big events. WebSocket
// clients open a dedicated socket (GET /api/ws?channel=input);
// WebRTC clients create their own input* data channels (see webrtc.ts).
// Both need the control tier for reports to take effect.

import { create, toBinary, type MessageInitShape } from "@bufbuild/protobuf";

import { ClientMessageSchema } from "./gen/proto_pb";
import type { InputReportSchema } from "./gen/input_pb";
import { connectWebSocket } from "./ws";

/** One report arm in init shape, e.g. `{ case: "keyboard", value: {...} }`. */
export type InputReportInit = Extract<
  MessageInitShape<typeof InputReportSchema>["report"],
  { case: string }
>;

/** A connected input pipe. Send never throws and never answers: input is
 * fire-and-forget by design (no id, no Response, no error reporting). */
export interface InputSender {
  send(report: InputReportInit): void;
  close(): void;
}

/** ClientMessage carrying exactly one input report, as wire bytes. */
export function encodeInput(report: InputReportInit): Uint8Array {
  return toBinary(
    ClientMessageSchema,
    create(ClientMessageSchema, { msg: { case: "input", value: { report } } }),
  );
}

/** GET /api/ws?channel=input — accepts input reports only; nothing flows back. Closing (or losing) the socket releases held keys
 * server-side. */
export async function connectInputWebSocket(
  baseUrl: string,
  token: string,
  onClose?: (reason: string) => void,
  signal?: AbortSignal,
): Promise<InputSender> {
  const transport = await connectWebSocket(baseUrl, token, { channel: "input", signal });
  transport.onClose = reason => onClose?.(reason);
  return {
    send: report => {
      // HID is fire-and-forget. Loss must not throw through blur/teardown
      // handlers and prevent the disconnected UI from being rendered.
      try {
        if (!transport.closed) transport.send(encodeInput(report));
      } catch {
        // The socket can close between the state check and send.
      }
    },
    close: () => transport.close(),
  };
}
