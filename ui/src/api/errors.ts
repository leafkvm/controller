// The one shape every failure takes (common.proto `Error`): what a
// `Response.error` carries, what the device's HTTP endpoints answer as a
// JSON body, and what the client makes up when there is no answer at all
// (ERROR_CODE_UNAVAILABLE). React-free; reporting lives in
// `@/hooks/useKvmClient` (`reportFailure`).

import { fromJson, type JsonValue } from "@bufbuild/protobuf";

import { ErrorCode, ErrorSchema, type Error as WireError } from "./gen/common_pb";

/** A failure as an exception, for the code paths that throw (file
 * transfers, multi-step helpers). `message` is the text to show;
 * `summary`, `detail` and `code` are the wire fields. */
export class RpcError extends Error {
  readonly summary: string;
  readonly detail: string;
  readonly code: ErrorCode;

  constructor(
    summary: string,
    detail = "",
    code: ErrorCode = ErrorCode.UNSPECIFIED,
    readonly status?: number,
  ) {
    super(describeError(summary, detail));
    this.name = "RpcError";
    this.summary = summary;
    this.detail = detail;
    this.code = code;
  }

  /** From the wire Error, or a failed request outcome (same fields). */
  static from({ message, detail, code }: Pick<WireError, "message" | "detail" | "code">): RpcError {
    return new RpcError(message || "request failed", detail, code);
  }

  /** The error body of a failed HTTP API call; falls back to the status
   * line (and whatever text came back) when it is not the JSON Error. */
  static async fromHttp(response: globalThis.Response): Promise<RpcError> {
    const text = await response.text().catch(() => "");
    try {
      const wire = fromJson(ErrorSchema, JSON.parse(text) as JsonValue, {
        ignoreUnknownFields: true,
      });
      if (wire.message) return new RpcError(wire.message, wire.detail, wire.code, response.status);
    } catch {
      // Not the JSON Error: a proxy, or an endpoint that predates it.
    }
    return new RpcError(
      `HTTP ${response.status} ${response.statusText}`.trim(),
      text,
      ErrorCode.UNSPECIFIED,
      response.status,
    );
  }
}

/** The text to show for a failure: what failed, then why. */
export function describeError(summary: string, detail: string): string {
  return detail ? `${summary}: ${detail}` : summary;
}

/** The text of anything thrown. */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
