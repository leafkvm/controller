// Public surface of the transport/API layer. Everything the UI touches
// comes through here, so this directory can later move to a shared
// package. Nothing in it touches React or the app's DOM — only browser
// platform APIs (WebSocket, RTCPeerConnection, WebCodecs).
//
// Module map (was documented in test-ui/README.md, which this replaced):
//   gen/         protobuf-es output from ../../../proto — `npm run proto`
//   transport.ts MessageChannel (whole binary frames) + MediaSession
//   session.ts   RpcSession: request ids, response correlation,
//                property/event fan-out. Transport-independent.
//   ws.ts        one WebSocket per logical channel (/api/ws?channel=...)
//   webrtc.ts    WebRTC transport: JSON signaling (/api/webrtc/offer,
//                /api/webrtc/candidate), the "rpc" data channel with
//                15 KiB flag-byte fragment framing, RTP media tracks
//   rt-media.ts  media over WebSocket (/api/rt): subscribe/ack, WebCodecs
//                decode captured back into a MediaStream
//   video-capability.ts  decode capability detection (RTP receiver
//                codecs / WebCodecs)
//   input.ts     the dedicated fire-and-forget HID pipe (a second
//                input socket; webrtc.ts adds the input* data-channel
//                flavor, abs mouse on an unordered/no-retransmit channel)
//   client.ts    connect(): pick a transport, get the same session +
//                media + openInput()/openTerminal() shape either way
//   terminal.ts  channel-owned terminal: open/input/resize, ready/output/exit
//   files.ts     file store (files.proto): typed list/rename/delete,
//                inline chunked read, inline + HTTP resumable uploads,
//                ranged HTTP download, cookie-authenticated download URLs
//   auth.ts      POST /api/auth/password, POST /api/auth/manual,
//                GET /api/status (no token: liveness + which grants work)
//   keyboardLayouts.ts  GET /api/keyboard-layouts/<id>: the characters a
//                layout can type (the server's keyboard::type table)
//
// Media must be chosen at connect time: WebRTC m-lines are only negotiated
// in the initial offer and the server never renegotiates.

export { deviceStatus, manualAuth, passwordAuth, type AuthResult, type DeviceStatus } from "./auth";
export { connect, type ConnectOptions, type KvmClient } from "./client";
export type { TerminalChannel, TerminalHandlers, TerminalOptions } from "./terminal";
export {
  deleteFile,
  downloadUrl,
  setDownloadCookie,
  httpRangedDownload,
  httpUpload,
  inlineRead,
  inlineUpload,
  listFiles,
  renameFile,
  type Progress,
  type TransferResult,
} from "./files";
export {
  canType,
  keyboardLayoutTable,
  type KeyboardLayoutTable,
  type KeyTap,
} from "./keyboardLayouts";
export type { InputReportInit, InputSender } from "./input";
export { RpcSession, type RequestArm, type SessionHandlers } from "./session";
export type { MediaSession, MessageChannel, TransportKind } from "./transport";
