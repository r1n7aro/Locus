// The installed Android app forwards same-origin GETs with the paired device's
// credentials. Its WebView protocol buffers each response before returning it.
// Keep in sync with remote_access/blobs.rs.
export const PART_BYTES = 512 * 1024;
const MAX_BYTES = 50 * 1024 * 1024;
const BINARY_URL = /^http:\/\/locus-binary\.localhost\/blob\/([\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12})$/i;
const PREFIX = "/remote/v1/blob/";

function validSize(size: number) {
  return Number.isSafeInteger(size) && size > 0 && size <= MAX_BYTES;
}

/** Inline Markdown needs only a still until tapped. The fragment is local
 * metadata for the full-screen viewer, never sent to the desktop. */
export function mediaPoster(url: string, size: number, mime: string): string | null {
  const id = BINARY_URL.exec(url)?.[1];
  if (!id || !validSize(size) || size <= PART_BYTES || !/^image\/(png|jpeg|gif)$/.test(mime)) return null;
  return PREFIX + id + "?poster#" + size;
}

export function mediaRequest(src: string, size: number, mime: string) {
  const id = BINARY_URL.exec(src)?.[1];
  if (id && validSize(size) && mime !== "image/svg+xml") {
    // Local Blob URLs let the native player seek without refetching the file.
    if (size <= PART_BYTES && mime.startsWith("image/")) return null;
    return { id, size, poster: mediaPoster(src, size, mime) };
  }
  if (!src.includes("?poster#")) return null;
  const url = new URL(src, location.href);
  if (url.origin !== location.origin || !url.pathname.startsWith(PREFIX) || url.search !== "?poster") return null;
  const posterId = url.pathname.slice(PREFIX.length);
  const bytes = Number(url.hash.slice(1));
  if (!validSize(bytes) || !BINARY_URL.test("http://locus-binary.localhost/blob/" + posterId)) return null;
  return { id: posterId, size: bytes, poster: src };
}

async function getPart(id: string, index: number, expected: number, signal: AbortSignal): Promise<Blob> {
  for (let attempt = 0; ; attempt++) {
    signal.throwIfAborted();
    try {
      const response = await fetch(PREFIX + id + "?part=" + index, { signal });
      if (!response.ok) throw new Error("Preview HTTP " + response.status);
      const part = await response.blob();
      if (part.size !== expected) throw new Error("Incomplete preview");
      return part;
    } catch (error) {
      if (signal.aborted || attempt >= 2) throw error;
      await new Promise(resolve => setTimeout(resolve, 250 * (attempt + 1)));
    }
  }
}

/** Keep only two requests in flight. The app has six shared asset slots.
 * Assemble Blob parts in order without base64 or a second JS byte buffer. */
export async function downloadMedia(
  request: NonNullable<ReturnType<typeof mediaRequest>>,
  signal: AbortSignal,
  progress: (percent: number) => void,
): Promise<Blob> {
  const { id, size } = request;
  const parts = new Array<Blob>(Math.ceil(size / PART_BYTES));
  let next = 0;
  let received = 0;
  async function worker() {
    while (next < parts.length) {
      const index = next++;
      const length = Math.min(PART_BYTES, size - index * PART_BYTES);
      const part = await getPart(id, index, length, signal);
      signal.throwIfAborted();
      parts[index] = part;
      received += length;
      progress(Math.floor(100 * received / size));
    }
  }
  await Promise.all([worker(), worker()]);
  const type = parts[0]!.type.split(";")[0]!;
  // Never create a same-origin document or active SVG from a workspace file.
  if (!/^(image\/(png|gif|jpeg|bmp|webp|avif|x-icon)|audio\/[\w.+-]+|video\/[\w.+-]+)$/.test(type)) {
    throw new Error("Invalid media type");
  }
  return new Blob(parts, { type });
}
