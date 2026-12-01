// Minimalist file browser over files.proto — deliberately plain, but it
// exercises the whole surface: list (kinds, writable, summaries,
// partials), rename/delete, inline chunked read, inline + HTTP resumable
// uploads (pause, resume, switch planes mid-file), plain and ranged HTTP
// downloads, files_changed auto-refresh and the FileStoreSpace property.

import { useEffect, useRef, useState } from "react";
import type { JsonValue } from "@bufbuild/protobuf";

import {
  deleteFile,
  downloadUrl,
  setDownloadCookie,
  httpRangedDownload,
  httpUpload,
  inlineRead,
  inlineUpload,
  listFiles,
  renameFile,
  type KvmClient,
} from "@/api/index";
import { FileKind, type FileEntry } from "@/api/gen/files_pb";

// Tops out at the 960 KiB inline chunk cap (api/files.ts clamps anyway).
const CHUNK_SIZES = [4096, 65536, 262144, 960 * 1024];

function joinPath(dir: string, name: string): string {
  return dir === "" ? name : `${dir}/${name}`;
}

function fmtBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = n;
  let unit = "B";
  for (const next of units) {
    if (value < 1024) break;
    value /= 1024;
    unit = next;
  }
  return `${value.toFixed(value >= 100 ? 0 : 1)} ${unit}`;
}

function summaryText(entry: FileEntry): string {
  switch (entry.summary.case) {
    case "image": {
      const { fsType, label } = entry.summary.value;
      return label ? `${fsType} "${label}"` : fsType;
    }
    default:
      return "";
  }
}

function saveBlob(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

export default function FilesPanel({
  client,
  baseUrl,
  token,
  changedTick,
  space,
  addLog,
}: {
  client: KvmClient;
  baseUrl: string;
  token: string;
  /** Bumped by TestPanel on every files_changed event; re-lists. */
  changedTick: number;
  /** The fileStoreSpace property as pushed (ProtoJSON), if seen yet. */
  space?: JsonValue;
  addLog: (tag: string, text: string) => void;
}) {
  const [path, setPath] = useState("");
  const [entries, setEntries] = useState<FileEntry[]>([]);
  const [listError, setListError] = useState("");

  // One transfer at a time; pause = abort the signal, the API returns the
  // committed offset and running the same transfer again resumes.
  const [progress, setProgress] = useState<{ label: string; done: number; total: number } | null>(
    null,
  );
  const [status, setStatus] = useState("");
  const abortRef = useRef<AbortController | null>(null);

  // Upload form.
  const fileRef = useRef<HTMLInputElement>(null);
  const [dest, setDest] = useState("");
  const [plane, setPlane] = useState<"inline" | "http">("inline");
  const [chunkSize, setChunkSize] = useState(262144);
  const [overwrite, setOverwrite] = useState(false);

  const refresh = async (at = path) => {
    try {
      setEntries(await listFiles(client.session, at));
      setListError("");
    } catch (e) {
      setEntries([]);
      setListError(String(e));
    }
  };

  useEffect(() => {
    // refresh() awaits list_files before it touches state; the lint rule
    // cannot see through the helper and reads it as a synchronous setState.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    refresh();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, path, changedTick]);

  const runTransfer = async (
    label: string,
    fn: (onProgress: (done: number, total: number) => void, signal: AbortSignal) => Promise<string>,
  ) => {
    if (progress) return;
    const controller = new AbortController();
    abortRef.current = controller;
    setProgress({ label, done: 0, total: 0 });
    setStatus("");
    try {
      const outcome = await fn(
        (done, total) => setProgress({ label, done, total }),
        controller.signal,
      );
      setStatus(`${label}: ${outcome}`);
      addLog("files", `${label}: ${outcome}`);
    } catch (e) {
      setStatus(`${label} failed: ${e}`);
      addLog("files", `${label} failed: ${e}`);
    } finally {
      abortRef.current = null;
      setProgress(null);
    }
  };

  const doUpload = () => {
    const file = fileRef.current?.files?.[0];
    if (!file) {
      setStatus("pick a file first");
      return;
    }
    const target = dest !== "" ? dest : joinPath(path, file.name);
    runTransfer(`${plane} upload → ${target}`, async (onProgress, signal) => {
      const result =
        plane === "inline"
          ? await inlineUpload(
              client.session,
              file,
              target,
              chunkSize,
              overwrite,
              onProgress,
              signal,
            )
          : await httpUpload(
              baseUrl,
              token,
              client.session,
              file,
              target,
              chunkSize,
              overwrite,
              onProgress,
              signal,
            );
      return result.done
        ? `done, ${fmtBytes(result.offset)}`
        : `paused at offset ${result.offset} — start again (either plane) to resume`;
    });
  };

  const doInlineRead = (entry: FileEntry) => {
    const target = joinPath(path, entry.name);
    runTransfer(`inline read ${target}`, async (onProgress, signal) => {
      const result = await inlineRead(client.session, target, chunkSize, onProgress, signal);
      if (!result.done || !result.data) return `paused at offset ${result.offset}`;
      saveBlob(new Blob([result.data as BlobPart]), entry.name);
      return `done, ${fmtBytes(result.offset)}`;
    });
  };

  const doRangedDownload = (entry: FileEntry) => {
    const target = joinPath(path, entry.name);
    runTransfer(`ranged download ${target}`, async (onProgress, signal) => {
      const result = await httpRangedDownload(
        baseUrl,
        token,
        target,
        chunkSize,
        onProgress,
        signal,
      );
      if (!result.done || !result.blob) return `paused at offset ${result.offset}`;
      saveBlob(result.blob, entry.name);
      return `done, ${fmtBytes(result.offset)}`;
    });
  };

  const doRename = async (entry: FileEntry) => {
    const from = joinPath(path, entry.name);
    const to = window.prompt(`rename/move ${from} to (path from store root):`, from);
    if (to === null || to === from) return;
    try {
      await renameFile(client.session, from, to, false);
    } catch (e) {
      if (String(e).includes("exists") && window.confirm(`${e}\n\nOverwrite ${to}?`)) {
        try {
          await renameFile(client.session, from, to, true);
        } catch (e2) {
          setStatus(`rename failed: ${e2}`);
        }
        return;
      }
      setStatus(`rename failed: ${e}`);
    }
  };

  const doDelete = async (entry: FileEntry) => {
    const target = joinPath(path, entry.name);
    const partial = entry.kind === FileKind.PARTIAL_UPLOAD;
    const dir = entry.kind === FileKind.DIRECTORY;
    const what = partial ? "partial upload" : dir ? "directory (recursive!)" : "file";
    if (!window.confirm(`delete ${what} ${target}?`)) return;
    try {
      await deleteFile(client.session, target, { recursive: dir, partialUpload: partial });
    } catch (e) {
      setStatus(`delete failed: ${e}`);
    }
  };

  const spaceJson = space as { bytesUsed?: string; bytesFree?: string } | undefined;
  const crumbs = path === "" ? [] : path.split("/");

  return (
    <section className="panel">
      <h2>
        files
        <button className="mini" onClick={() => refresh()}>
          refresh
        </button>
        {spaceJson && (
          <small className="space">
            {" "}
            used {fmtBytes(Number(spaceJson.bytesUsed ?? 0))} · free{" "}
            {fmtBytes(Number(spaceJson.bytesFree ?? 0))}
          </small>
        )}
      </h2>

      <div className="crumbs">
        <button className="mini" onClick={() => setPath("")}>
          (root)
        </button>
        {crumbs.map((part, i) => (
          <button
            key={i}
            className="mini"
            onClick={() => setPath(crumbs.slice(0, i + 1).join("/"))}
          >
            {part}/
          </button>
        ))}
      </div>
      {listError !== "" && <pre className="error">{listError}</pre>}

      <table className="files-table">
        <tbody>
          {entries.map(entry => {
            const kind = FileKind[entry.kind]?.toLowerCase() ?? String(entry.kind);
            return (
              <tr key={`${entry.name}:${entry.kind}`}>
                <td className="name">
                  {entry.kind === FileKind.DIRECTORY ? (
                    <button className="mini" onClick={() => setPath(joinPath(path, entry.name))}>
                      {entry.name}/
                    </button>
                  ) : (
                    entry.name
                  )}
                  {!entry.writable && <span className="badge ro">ro</span>}
                </td>
                <td>{kind}</td>
                <td className="num">
                  {entry.kind === FileKind.PARTIAL_UPLOAD
                    ? `${fmtBytes(Number(entry.size))} / ${fmtBytes(Number(entry.expectedSize))}`
                    : entry.kind === FileKind.DIRECTORY
                      ? ""
                      : fmtBytes(Number(entry.size))}
                </td>
                <td>{summaryText(entry)}</td>
                <td>
                  {entry.modifiedAtUnixMs !== 0n &&
                    new Date(Number(entry.modifiedAtUnixMs)).toLocaleString("en-GB")}
                </td>
                <td className="actions">
                  {entry.kind === FileKind.REGULAR && (
                    <>
                      <a
                        className="mini-link"
                        href={downloadUrl(baseUrl, joinPath(path, entry.name))}
                        download={entry.name}
                        onClick={() => setDownloadCookie(token)}
                        title="plain HTTP download (cookie-authenticated link)"
                      >
                        dl
                      </a>
                      <button
                        className="mini"
                        disabled={!!progress}
                        onClick={() => doRangedDownload(entry)}
                        title="chunked Range/If-Range download"
                      >
                        ranged
                      </button>
                      <button
                        className="mini"
                        disabled={!!progress}
                        onClick={() => doInlineRead(entry)}
                        title="chunked read_file over the session"
                      >
                        read
                      </button>
                    </>
                  )}
                  {entry.kind === FileKind.PARTIAL_UPLOAD && (
                    <button
                      className="mini"
                      title="prefill the upload form with this path; pick the same file to resume"
                      onClick={() => setDest(joinPath(path, entry.name))}
                    >
                      resume→form
                    </button>
                  )}
                  {entry.kind !== FileKind.PARTIAL_UPLOAD && (
                    <button className="mini" onClick={() => doRename(entry)}>
                      rename
                    </button>
                  )}
                  <button className="mini" onClick={() => doDelete(entry)}>
                    delete
                  </button>
                </td>
              </tr>
            );
          })}
          {entries.length === 0 && listError === "" && (
            <tr>
              <td>
                <small>(empty)</small>
              </td>
            </tr>
          )}
        </tbody>
      </table>

      <div className="row upload-form">
        <input
          ref={fileRef}
          type="file"
          onChange={e => {
            const file = e.target.files?.[0];
            if (file) setDest(joinPath(path, file.name));
          }}
        />
        <input
          className="dest"
          value={dest}
          onChange={e => setDest(e.target.value)}
          placeholder="destination path (parents auto-created)"
        />
        <label className="inline">
          <input type="radio" checked={plane === "inline"} onChange={() => setPlane("inline")} />
          inline
        </label>
        <label className="inline">
          <input type="radio" checked={plane === "http"} onChange={() => setPlane("http")} />
          HTTP
        </label>
        <label className="inline">
          chunk
          <select value={chunkSize} onChange={e => setChunkSize(Number(e.target.value))}>
            {CHUNK_SIZES.map(size => (
              <option key={size} value={size}>
                {fmtBytes(size)}
              </option>
            ))}
          </select>
        </label>
        <label className="inline">
          <input
            type="checkbox"
            checked={overwrite}
            onChange={e => setOverwrite(e.target.checked)}
          />
          overwrite
        </label>
        {progress === null ? (
          <button className="primary" onClick={doUpload}>
            upload
          </button>
        ) : (
          <button onClick={() => abortRef.current?.abort()}>pause</button>
        )}
      </div>

      {progress && (
        <p className="stats">
          <span>{progress.label}</span>
          <progress value={progress.done} max={progress.total > 0 ? progress.total : 1} />
          <span>
            {fmtBytes(progress.done)}
            {progress.total > 0 ? ` / ${fmtBytes(progress.total)}` : ""}
          </span>
        </p>
      )}
      {status !== "" && <pre className="response">{status}</pre>}
      <p>
        <small>
          chunk size applies to every transfer (inline read/upload, HTTP slices). pause an upload,
          then upload the same file to the same destination on either plane to resume from the
          committed offset.
        </small>
      </p>
    </section>
  );
}
