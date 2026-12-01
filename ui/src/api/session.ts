// Transport-independent protocol session: request/response correlation,
// property-update and event fan-out. The mirror of the server's
// session.rs, over any MessageChannel.

import { create, fromBinary, toBinary } from "@bufbuild/protobuf";

import {
  ClientMessageSchema,
  ResponseSchema,
  ServerMessageSchema,
  type Event,
  type Property,
  type Request,
  type Response,
  type ServerMessage,
} from "./gen/proto_pb";
import { ErrorCode } from "./gen/common_pb";
import type { InputReport } from "./gen/input_pb";
import type { MessageChannel } from "./transport";

export type RequestArm = NonNullable<Request["req"]>;

const REQUEST_TIMEOUT_MS = 15_000;

export interface SessionHandlers {
  onProperty?: (property: Property) => void;
  onEvent?: (event: Event) => void;
  /** Every decoded server message, for logging. */
  onMessage?: (message: ServerMessage) => void;
  onClose?: (reason: string) => void;
}

export class RpcSession {
  private nextId = 1;
  private closed = false;
  private pending = new Map<
    number,
    { resolve: (r: Response) => void; timer: ReturnType<typeof setTimeout> }
  >();

  constructor(
    private readonly transport: MessageChannel,
    private readonly handlers: SessionHandlers = {},
  ) {
    transport.onFrame = frame => this.handleFrame(frame);
    transport.onClose = reason => this.finish(reason);
    if (transport.closed) this.finish("transport closed while connecting");
  }

  get transportKind() {
    return this.transport.kind;
  }

  /** Send one request arm; resolves with the matching Response (or a
   * synthesized error on timeout / transport loss — never rejects). */
  request(req: RequestArm): Promise<Response> {
    const id = this.nextId++;
    if (this.closed)
      return Promise.resolve(errorResponse(id, "transport closed", "session closed"));
    const message = create(ClientMessageSchema, {
      msg: { case: "request", value: { id, req } },
    });
    return new Promise(resolve => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        resolve(errorResponse(id, "timeout", `no response within ${REQUEST_TIMEOUT_MS} ms`));
      }, REQUEST_TIMEOUT_MS);
      this.pending.set(id, { resolve, timer });
      try {
        this.transport.send(toBinary(ClientMessageSchema, message));
      } catch (error) {
        clearTimeout(timer);
        this.pending.delete(id);
        resolve(
          errorResponse(
            id,
            "transport send failed",
            error instanceof Error ? error.message : String(error),
          ),
        );
      }
    });
  }

  /** Fire-and-forget HID input; no id, no response. */
  sendInput(input: InputReport): void {
    if (this.closed) return;
    const message = create(ClientMessageSchema, { msg: { case: "input", value: input } });
    try {
      this.transport.send(toBinary(ClientMessageSchema, message));
    } catch {
      this.finish("input transport send failed");
    }
  }

  close(): void {
    this.finish();
  }

  private finish(reason?: string): void {
    if (this.closed) return;
    this.closed = true;
    this.transport.onFrame = null;
    this.transport.onClose = null;
    for (const [id, { resolve, timer }] of this.pending) {
      clearTimeout(timer);
      resolve(errorResponse(id, "transport closed", reason ?? "session closed"));
    }
    this.pending.clear();
    this.transport.close();
    if (reason !== undefined) this.handlers.onClose?.(reason);
  }

  private handleFrame(frame: Uint8Array): void {
    let message: ServerMessage;
    try {
      message = fromBinary(ServerMessageSchema, frame);
    } catch (e) {
      console.warn("dropping undecodable server message", e);
      return;
    }
    this.handlers.onMessage?.(message);
    switch (message.msg.case) {
      case "response": {
        const response = message.msg.value;
        const entry = this.pending.get(response.id);
        if (entry) {
          this.pending.delete(response.id);
          clearTimeout(entry.timer);
          entry.resolve(response);
        }
        break;
      }
      case "propertyUpdate":
        this.handlers.onProperty?.(message.msg.value);
        break;
      case "event":
        this.handlers.onEvent?.(message.msg.value);
        break;
    }
  }
}

/** Locally synthesized error in the wire Response shape, so callers have
 * exactly one result type to handle. Always UNAVAILABLE: the request got
 * no answer. */
function errorResponse(id: number, message: string, detail: string): Response {
  return create(ResponseSchema, {
    id,
    resp: { case: "error", value: { message, detail, code: ErrorCode.UNAVAILABLE } },
  });
}
