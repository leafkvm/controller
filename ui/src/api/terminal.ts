// One terminal protocol instance owns exactly one binary message channel.
import { create, fromBinary, toBinary, type MessageInitShape } from "@bufbuild/protobuf";

import {
  TerminalClientMessageSchema,
  TerminalServerMessageSchema,
  type TerminalExit,
} from "./gen/terminal_pb";
import type { MessageChannel } from "./transport";

export interface TerminalOptions {
  rows: number;
  cols: number;
  /** Omit for the account's login shell; otherwise execute directly. */
  executable?: string;
  /** Arguments excluding argv[0]; requires executable. */
  args?: string[];
}
export interface TerminalHandlers {
  onOutput(data: Uint8Array): void;
  onExit(exit: TerminalExit): void;
  onClose(reason: string): void;
}
export interface TerminalChannel {
  readonly closed: boolean;
  input(data: Uint8Array): void;
  resize(rows: number, cols: number): void;
  close(): void;
}

export function startTerminal(
  transport: MessageChannel,
  options: TerminalOptions,
  handlers: TerminalHandlers,
  signal: AbortSignal,
  onDisposed: (terminal: TerminalChannel) => void,
): Promise<TerminalChannel> {
  return new Promise((resolve, reject) => {
    let ready = false;
    let closed = false;
    const cleanup = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", aborted);
      transport.onFrame = transport.onClose = null;
      transport.close();
      onDisposed(terminal);
    };
    const finish = (reason?: string) => {
      if (closed) return;
      closed = true;
      cleanup();
      if (!ready) reject(new Error(reason ?? "terminal opening cancelled"));
      else if (reason) handlers.onClose(reason);
    };
    const aborted = () => finish();
    const timer = setTimeout(() => finish("terminal opening timed out"), 15_000);
    const send = (msg: MessageInitShape<typeof TerminalClientMessageSchema>) => {
      if (closed) return;
      try {
        transport.send(
          toBinary(TerminalClientMessageSchema, create(TerminalClientMessageSchema, msg)),
        );
      } catch (error) {
        finish(error instanceof Error ? error.message : String(error));
      }
    };
    const terminal: TerminalChannel = {
      get closed() {
        return closed;
      },
      input: data => {
        for (let offset = 0; offset < data.length && !closed; offset += 64 * 1024) {
          send({ msg: { case: "input", value: data.subarray(offset, offset + 64 * 1024) } });
        }
      },
      resize: (rows, cols) => send({ msg: { case: "resize", value: { rows, cols } } }),
      close: () => finish(),
    };
    transport.onClose = reason => finish(reason);
    transport.onFrame = frame => {
      try {
        const { msg } = fromBinary(TerminalServerMessageSchema, frame);
        switch (msg.case) {
          case "ready":
            if (ready) {
              finish("unexpected terminal ready message");
              return;
            }
            ready = true;
            clearTimeout(timer);
            resolve(terminal);
            break;
          case "output":
            if (!ready) {
              finish("terminal output before ready");
              return;
            }
            handlers.onOutput(msg.value);
            break;
          case "exit": {
            const wasReady = ready;
            closed = true;
            cleanup();
            if (!wasReady) reject(new Error(msg.value.error ?? "terminal exited before ready"));
            else handlers.onExit(msg.value);
            break;
          }
          default:
            finish("invalid terminal message");
        }
      } catch {
        finish("invalid terminal message");
      }
    };
    signal.addEventListener("abort", aborted, { once: true });
    if (signal.aborted) aborted();
    else if (transport.closed) finish("terminal channel closed while opening");
    else
      send({
        msg: {
          case: "open",
          value: {
            rows: options.rows,
            cols: options.cols,
            executable: options.executable,
            args: options.args,
          },
        },
      });
  });
}
