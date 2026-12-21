// @vitest-environment jsdom
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { connectAppBridge } from "../mobile/bridge";

afterEach(() => {
  clearMocks();
  vi.restoreAllMocks();
});

it.each([true, false])("resubscribes on return and handles native probing=%s", async (probing) => {
  type Channel = { onmessage: (message: { kind: "resync"; reason: string }) => void };
  const channels: Channel[] = [];
  const wake = vi.fn(() => probing ? true : null);
  mockIPC((method, args) => {
    if (method === "remote_subscribe") channels.push((args as { onMessage: Channel }).onMessage);
    if (method === "remote_wake") return wake();
    if (method === "remote_invoke") return { methods: [] };
  });
  const bridge = await connectAppBridge();
  const resync = vi.fn();
  bridge.onResync(resync);
  const visibility = vi.spyOn(document, "visibilityState", "get");
  try {
    visibility.mockReturnValue("hidden");
    document.dispatchEvent(new Event("visibilitychange"));
    expect(channels).toHaveLength(1);
    visibility.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new Event("online"));
    await vi.waitFor(() => expect(wake).toHaveBeenCalledOnce());
    expect(channels).toHaveLength(2);
    channels[0]!.onmessage({ kind: "resync", reason: "stale" });
    if (probing) {
      expect(resync).not.toHaveBeenCalled();
      channels[1]!.onmessage({ kind: "resync", reason: "foreground" });
    }
    expect(resync).toHaveBeenCalledExactlyOnceWith("foreground");
  } finally {
    bridge.dispose();
  }
  window.dispatchEvent(new Event("online"));
  expect(channels).toHaveLength(2);
});
