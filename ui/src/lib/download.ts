/** Save image bytes as `<prefix>-<timestamp>.<ext>`. */
export function downloadImage(bytes: Uint8Array, ext: "png" | "jpeg", prefix: string) {
  const url = URL.createObjectURL(
    new Blob([bytes.slice() as BufferSource], { type: `image/${ext}` }),
  );
  const a = document.createElement("a");
  a.href = url;
  const ts = new Date().toISOString().replace(/[:.]/g, "-");
  a.download = `${prefix}-${ts}.${ext}`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}
