// File-store client (files.proto): typed wrappers over the six inline
// actions plus the HTTP transfer plane. Both planes drive the same
// server-side upload session — a transfer can pause on one and resume on
// the other. Transfers report progress via callback and pause via
// AbortSignal; a paused transfer returns { done: false } instead of
// throwing, and simply running it again resumes (begin_file_upload hands
// back the committed offset). Failures throw `RpcError`.

import { create } from "@bufbuild/protobuf";

import {
  BeginFileUploadRequestSchema,
  DeleteFileRequestSchema,
  ListFilesRequestSchema,
  ReadFileRequestSchema,
  RenameFileRequestSchema,
  UploadFileChunkRequestSchema,
  type BeginFileUploadResponse,
  type FileEntry,
  type ListFilesResponse,
  type ReadFileResponse,
  type UploadFileChunkResponse,
} from "./gen/files_pb";
import { RpcError } from "./errors";
import { authenticatedFetch } from "./authenticated-http";
import type { Response } from "./gen/proto_pb";
import type { RpcSession } from "./session";
import { httpUrl } from "./transport";

export type Progress = (bytes: number, total: number) => void;

/** Largest data payload of one inline transfer message, both directions
 * (files.proto): the server clamps read_file responses to it and rejects
 * larger upload_file_chunk data. Chunk + protobuf envelope then fits the
 * WebRTC transport's 1 MiB rpc message cap. */
export const INLINE_CHUNK_CAP = 960 * 1024;

/** A pausable transfer's outcome: done, or paused at `offset` (resume by
 * running the same transfer again). */
export interface TransferResult {
  done: boolean;
  offset: number;
}

/** The response arms this module consumes. */
interface RespValues {
  listFiles: ListFilesResponse;
  readFile: ReadFileResponse;
  beginFileUpload: BeginFileUploadResponse;
  uploadFileChunk: UploadFileChunkResponse;
}

/** Throws the wire error arm as an RpcError; otherwise returns the
 * expected response arm's value. */
function expect<C extends keyof RespValues>(response: Response, arm: C): RespValues[C] {
  if (response.resp.case === "error") throw RpcError.from(response.resp.value);
  if (response.resp.case !== arm) {
    throw new RpcError(`unexpected response arm: ${response.resp.case ?? "empty"}`);
  }
  return response.resp.value as RespValues[C];
}

/** rename/delete succeed with an empty response; only error is meaningful. */
function expectOk(response: Response): void {
  if (response.resp.case === "error") throw RpcError.from(response.resp.value);
}

export async function listFiles(session: RpcSession, path: string): Promise<FileEntry[]> {
  const response = await session.request({
    case: "listFiles",
    value: create(ListFilesRequestSchema, { path }),
  });
  return expect(response, "listFiles").entries;
}

export async function renameFile(
  session: RpcSession,
  from: string,
  to: string,
  overwrite: boolean,
): Promise<void> {
  expectOk(
    await session.request({
      case: "renameFile",
      value: create(RenameFileRequestSchema, { from, to, overwrite }),
    }),
  );
}

export async function deleteFile(
  session: RpcSession,
  path: string,
  opts: { recursive?: boolean; partialUpload?: boolean } = {},
): Promise<void> {
  expectOk(
    await session.request({
      case: "deleteFile",
      value: create(DeleteFileRequestSchema, {
        path,
        recursive: opts.recursive ?? false,
        partialUpload: opts.partialUpload ?? false,
      }),
    }),
  );
}

async function beginUpload(
  session: RpcSession,
  path: string,
  size: number,
  overwrite: boolean,
): Promise<BeginFileUploadResponse> {
  const response = await session.request({
    case: "beginFileUpload",
    value: create(BeginFileUploadRequestSchema, { path, size: BigInt(size), overwrite }),
  });
  return expect(response, "beginFileUpload");
}

/** Whole-file read over the inline plane, `chunkSize` bytes per
 * read_file request. Restarts from zero if (file_size, mtime) change
 * mid-read (the file was replaced). */
export async function inlineRead(
  session: RpcSession,
  path: string,
  chunkSize: number,
  onProgress: Progress,
  signal?: AbortSignal,
): Promise<TransferResult & { data?: Uint8Array }> {
  chunkSize = Math.min(chunkSize, INLINE_CHUNK_CAP);
  let parts: Uint8Array[] = [];
  let offset = 0;
  let size: bigint | null = null;
  let mtime = 0n;
  for (;;) {
    if (signal?.aborted) return { done: false, offset };
    const chunk = expect(
      await session.request({
        case: "readFile",
        value: create(ReadFileRequestSchema, { path, offset: BigInt(offset), length: chunkSize }),
      }),
      "readFile",
    );
    if (size !== null && (chunk.fileSize !== size || chunk.modifiedAtUnixMs !== mtime)) {
      parts = [];
      offset = 0;
      size = null;
      continue;
    }
    size = chunk.fileSize;
    mtime = chunk.modifiedAtUnixMs;
    parts.push(chunk.data);
    offset += chunk.data.length;
    onProgress(offset, Number(size));
    if (offset >= Number(size)) break;
    if (chunk.data.length === 0) throw new RpcError("empty read before end of file");
  }
  const data = new Uint8Array(offset);
  let at = 0;
  for (const part of parts) {
    data.set(part, at);
    at += part.length;
  }
  return { done: true, offset, data };
}

/** Upload over the inline plane: begin_file_upload (which yields the
 * resume point) + sequential upload_file_chunk. */
export async function inlineUpload(
  session: RpcSession,
  file: Blob,
  path: string,
  chunkSize: number,
  overwrite: boolean,
  onProgress: Progress,
  signal?: AbortSignal,
): Promise<TransferResult> {
  chunkSize = Math.min(chunkSize, INLINE_CHUNK_CAP);
  const begin = await beginUpload(session, path, file.size, overwrite);
  let offset = Number(begin.offset);
  onProgress(offset, file.size);
  if (begin.uploadId === "") return { done: true, offset }; // finalized by Begin (zero-size etc.)
  while (offset < file.size) {
    if (signal?.aborted) return { done: false, offset };
    const data = new Uint8Array(await file.slice(offset, offset + chunkSize).arrayBuffer());
    const response = await session.request({
      case: "uploadFileChunk",
      value: create(UploadFileChunkRequestSchema, {
        uploadId: begin.uploadId,
        offset: BigInt(offset),
        data,
      }),
    });
    offset = Number(expect(response, "uploadFileChunk").offset);
    onProgress(offset, file.size);
  }
  return { done: true, offset };
}

/** Upload over the HTTP plane: begin_file_upload (inline) names the
 * session, then PATCH /api/file/upload/{id} appends one slice at a time
 * with the Upload-Offset header. A 409 carries the server's committed
 * offset — adopt it and continue. Pausing mid-PATCH keeps whatever
 * reached the server; HEAD recovers the committed offset. */
export async function httpUpload(
  baseUrl: string,
  token: string,
  session: RpcSession,
  file: Blob,
  path: string,
  sliceSize: number,
  overwrite: boolean,
  onProgress: Progress,
  signal?: AbortSignal,
): Promise<TransferResult> {
  const begin = await beginUpload(session, path, file.size, overwrite);
  let offset = Number(begin.offset);
  onProgress(offset, file.size);
  if (begin.uploadId === "") return { done: true, offset };
  const url = httpUrl(baseUrl, `/api/file/upload/${begin.uploadId}`);
  while (offset < file.size) {
    if (signal?.aborted) return { done: false, offset };
    const body = await file.slice(offset, offset + sliceSize).arrayBuffer();
    let response: globalThis.Response;
    try {
      response = await authenticatedFetch(baseUrl, token, url, {
        method: "PATCH",
        headers: { "Upload-Offset": String(offset) },
        body,
        signal,
      });
    } catch (e) {
      if (signal?.aborted) {
        // Aborted mid-body: the server kept what arrived. HEAD tells us
        // where it stands (and exercises the resume-point endpoint).
        const head = await authenticatedFetch(baseUrl, token, url, { method: "HEAD" }).catch(
          () => null,
        );
        const committed = head?.headers.get("Upload-Offset");
        return {
          done: false,
          offset: committed !== null && committed !== undefined ? Number(committed) : offset,
        };
      }
      throw e;
    }
    if (response.status === 409) {
      const committed = response.headers.get("Upload-Offset");
      if (committed === null) throw await RpcError.fromHttp(response); // busy, not offset mismatch
      offset = Number(committed);
      continue;
    }
    if (!response.ok) throw await RpcError.fromHttp(response);
    offset = Number(response.headers.get("Upload-Offset") ?? offset + body.byteLength);
    onProgress(offset, file.size);
  }
  return { done: true, offset };
}

/** Chunked GET /api/file/download with Range + If-Range: each round trip
 * fetches `chunkSize` bytes; the ETag pins the version, and a 200 (file
 * replaced, If-Range miss) restarts with the full body it already
 * carries. */
export async function httpRangedDownload(
  baseUrl: string,
  token: string,
  path: string,
  chunkSize: number,
  onProgress: Progress,
  signal?: AbortSignal,
): Promise<TransferResult & { blob?: Blob }> {
  const url = httpUrl(baseUrl, `/api/file/download?path=${encodeURIComponent(path)}`);
  const parts: ArrayBuffer[] = [];
  let offset = 0;
  let total = Infinity;
  let etag: string | null = null;
  while (offset < total) {
    if (signal?.aborted) return { done: false, offset };
    const headers: Record<string, string> = {
      Range: `bytes=${offset}-${offset + chunkSize - 1}`,
    };
    if (etag !== null) headers["If-Range"] = etag;
    const response = await authenticatedFetch(baseUrl, token, url, { headers, signal });
    if (response.status === 200) {
      // If-Range miss (or first fetch of an empty file): the response is
      // already the whole current file.
      const body = await response.arrayBuffer();
      onProgress(body.byteLength, body.byteLength);
      return { done: true, offset: body.byteLength, blob: new Blob([body]) };
    }
    if (response.status === 416) {
      // Content-Range: bytes */<size> — the file shrank to before our
      // offset (or is empty); done only if we are exactly at its end.
      const size = Number(response.headers.get("Content-Range")?.match(/\*\/(\d+)/)?.[1] ?? NaN);
      if (offset === size) break;
      throw await RpcError.fromHttp(response);
    }
    if (response.status !== 206) throw await RpcError.fromHttp(response);
    etag ??= response.headers.get("ETag");
    const match = response.headers.get("Content-Range")?.match(/bytes \d+-\d+\/(\d+)/);
    if (match) total = Number(match[1]);
    const body = await response.arrayBuffer();
    parts.push(body);
    offset += body.byteLength;
    onProgress(offset, total);
  }
  return { done: true, offset, blob: new Blob(parts) };
}

/** Plain <a href> download URL. A link cannot carry a header, so the
 * token goes in the cookie [`setDownloadCookie`] keeps. */
export function downloadUrl(baseUrl: string, path: string): string {
  return httpUrl(baseUrl, `/api/file/download?path=${encodeURIComponent(path)}`);
}

/** Store the session token (empty = remove it) in the cookie that only
 * /api/file/download reads (DOWNLOAD_COOKIE in transport/http.rs). The
 * path scope keeps it off every other request; it is a session cookie,
 * so a paused browser download can still resume. */
export function setDownloadCookie(token: string): void {
  const attributes =
    "Path=/api/file/download; SameSite=Strict" +
    (window.location.protocol === "https:" ? "; Secure" : "");
  document.cookie = token
    ? `leafkvm_dl=${token}; ${attributes}`
    : `leafkvm_dl=; ${attributes}; Max-Age=0`;
}
