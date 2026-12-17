// @vitest-environment jsdom
import { createPinia } from "pinia";
import { createApp, h, nextTick, type App } from "vue";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import MarkdownRenderer from "../components/MarkdownRenderer.vue";
import { closeImageLightbox } from "../components/ui/imageLightboxService";
import * as markdownImages from "../services/markdownImage";
import { installRemoteClientTransport } from "../services/remoteClient";
import { mediaRequest } from "../mobile/media";

let app: App | null = null;
let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
});

afterEach(async () => {
  closeImageLightbox();
  await nextTick();
  app?.unmount();
  app = null;
  document.body.replaceChildren();
});

async function mountImage(props: Record<string, unknown> = {}): Promise<HTMLImageElement> {
  app = createApp({ render: () => h(MarkdownRenderer, { content: "![north map](https://example.com/north.png)", ...props }) });
  app.use(createPinia());
  app.mount(host);
  await vi.waitFor(() => expect(host.querySelector("img.md-image-preview")).not.toBeNull());
  const image = host.querySelector<HTMLImageElement>("img.md-image-preview")!;
  image.dataset.mdImageState = "ready";
  return image;
}

describe("MarkdownRenderer images", () => {
  it("hands the phone viewer a downloadable original for a large inline GIF", async () => {
    const disconnect = installRemoteClientTransport({
      setInterests: async () => {},
      subscribeWorkspaceEvents: () => () => {},
    });
    const id = "0f8fad5b-d9cb-469f-a165-70867728950e";
    const size = 17_903_829;
    const resolver = vi.spyOn(markdownImages, "resolveMarkdownImage").mockResolvedValue({
      url: "http://locus-binary.localhost/blob/" + id, byteSize: size,
      mimeType: "image/gif", displayPath: "Assets/demo.gif",
    });
    try {
      const onOpenImage = vi.fn();
      const image = await mountImage({
        onOpenImage, content: "![demo](Assets/demo.gif)", workspaceRef: { checkoutId: "test" },
      });
      await vi.waitFor(() => expect(image.src).toContain("?poster#"));
      expect(image.closest("[data-gif-poster]")).not.toBeNull();
      image.click();
      expect(mediaRequest(onOpenImage.mock.calls[0]![0], 0, "")).toMatchObject({ id, size });
    } finally {
      resolver.mockRestore();
      disconnect();
    }
  });

  it("floats document images in a lightbox when the host has no viewer of its own", async () => {
    const image = await mountImage();
    image.click();
    await nextTick();
    const lightbox = document.querySelector<HTMLElement>(".image-lightbox");
    expect(lightbox).not.toBeNull();
    expect(lightbox?.querySelector(".image-lightbox-image")?.getAttribute("src")).toBe(image.src);
    expect(lightbox?.querySelector(".image-lightbox-caption")?.textContent).toBe("north map");

    lightbox?.querySelector<HTMLButtonElement>(".image-lightbox-close")?.click();
    await vi.waitFor(() => expect(document.querySelector(".image-lightbox")).toBeNull());
  });

  it("hands images to a host viewer such as Chat instead", async () => {
    const onOpenImage = vi.fn();
    const image = await mountImage({ onOpenImage });
    image.click();
    await nextTick();
    expect(onOpenImage).toHaveBeenCalledWith(image.src);
    expect(document.querySelector(".image-lightbox")).toBeNull();
  });
});
