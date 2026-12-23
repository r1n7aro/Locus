import { afterEach, describe, expect, it, vi } from "vitest";
import { downloadMedia, mediaPoster, mediaRequest, PART_BYTES } from "../mobile/media";

const id = "0f8fad5b-d9cb-469f-a165-70867728950e";
const url = "http://locus-binary.localhost/blob/" + id;
const endpoint = "/remote/v1/blob/" + id;
const size = PART_BYTES * 2 + 19;

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("mobile media", () => {
  it("uses a lightweight inline poster and resolves it to the original only on tap", () => {
    vi.stubGlobal("location", new URL("http://locus-remote.localhost/m/"));
    for (const mime of ["image/png", "image/jpeg", "image/gif"]) {
      const poster = mediaPoster(url, size, mime)!;
      expect(poster).toBe(endpoint + "?poster#" + size);
      expect(mediaRequest(new URL(poster, location.href).href, 0, "")).toMatchObject({ id, size });
      expect(mediaRequest("https://other.example" + poster, 0, "")).toBeNull();
    }
    expect(mediaPoster(url, PART_BYTES, "image/png")).toBeNull();
    expect(mediaRequest(url, size, "image/svg+xml")).toBeNull();
    expect(mediaRequest(url + "/../file", size, "video/mp4")).toBeNull();
    expect(mediaRequest(url, 51 * 1024 * 1024, "video/mp4")).toBeNull();
    expect(mediaRequest("data:image/png;base64,AAAA", 0, "")).toBeNull();
  });

  it.each(["image/gif", "image/png", "video/mp4", "audio/mpeg"])(
    "restores %s in byte order when the first part has to be retried", async (type) => {
      vi.useFakeTimers();
      const calls: number[] = [];
      const progress: number[] = [];
      vi.stubGlobal("fetch", async (path: string) => {
        expect(path.startsWith(endpoint + "?part=")).toBe(true);
        const index = Number(path.split("=")[1]);
        calls.push(index);
        if (calls.length === 1) return new Response("timeout", { status: 504 });
        return new Response(new Uint8Array(index === 2 ? 19 : PART_BYTES).fill(index), {
          headers: { "Content-Type": type },
        });
      });
      const result = downloadMedia(mediaRequest(url, size, type)!, new AbortController().signal, p => progress.push(p));
      await vi.runAllTimersAsync();
      const blob = await result;
      expect(calls).toEqual([0, 1, 2, 0]);
      expect(progress[progress.length - 1]).toBe(100);
      expect(blob.type).toBe(type);
      expect(blob.size).toBe(size);
      const data = new Uint8Array(await blob.arrayBuffer());
      expect([data[0], data[PART_BYTES], data[data.length - 1]]).toEqual([0, 1, 2]);
    },
  );

  it("stops scheduling requests when the viewer closes", async () => {
    const controller = new AbortController();
    const fetch = vi.fn(async () => new Response(new Uint8Array(PART_BYTES)));
    vi.stubGlobal("fetch", fetch);
    await expect(downloadMedia(mediaRequest(url, size, "video/mp4")!, controller.signal,
      () => controller.abort())).rejects.toMatchObject({ name: "AbortError" });
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it("never creates a local media URL from an HTML error page", async () => {
    vi.stubGlobal("fetch", async () => new Response("bad", { headers: { "Content-Type": "text/html" } }));
    await expect(downloadMedia(mediaRequest(url, 3, "video/mp4")!, new AbortController().signal,
      () => {})).rejects.toThrow("Invalid media type");
  });
});
