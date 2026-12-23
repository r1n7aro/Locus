// @vitest-environment jsdom
import { createApp, nextTick } from "vue";
import { expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import HomeScreen from "../mobile/HomeScreen.vue";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../i18n", () => ({ t: (key: string) => key }));
vi.mock("../composables/useFormatters", () => ({ formatSessionTime: vi.fn() }));
vi.mock("../composables/useDisplaySettings", () => ({ useDisplaySettings: () => ({ state: {} }) }));
vi.mock("../services/sessionAttention", () => ({ reloadSessionAttention: async () => {} }));
vi.mock("../services/windowEventInterests", () => ({ watchWindowEventInterests: () => vi.fn() }));
vi.mock("../mobile/events", () => ({ onWorkspaceEvent: () => vi.fn() }));
vi.mock("../mobile/api", () => ({ loadProjects: async () => [], indexProjects: vi.fn() }));

it.each([true, false])("opens native alert settings only on Android (%s)", async (android) => {
  const userAgent = vi.spyOn(navigator, "userAgent", "get").mockReturnValue(android ? "Android 14" : "Desktop");
  vi.mocked(invoke).mockClear();
  const host = document.createElement("div");
  const app = createApp(HomeScreen, { desktopName: "Test", connected: true, refreshToken: 0 });
  app.mount(host);
  try {
    host.querySelector<HTMLButtonElement>(".m-menu-anchor button")!.click();
    await nextTick();
    const button = Array.from(host.querySelectorAll<HTMLButtonElement>(".m-menu-item"))
      .find((item) => item.textContent?.includes("mobile.home.notifications"));
    expect(Boolean(button)).toBe(android);
    expect(invoke).not.toHaveBeenCalled();
    if (button) {
      vi.mocked(invoke).mockRejectedValueOnce(new Error("Older phone app"));
      button.click();
      await nextTick();
      await nextTick();
      expect(invoke).toHaveBeenCalledWith("remote_notification_settings");
      expect(host.textContent).toContain("mobile.home.notificationsUnavailable");
    }
  } finally {
    app.unmount();
    userAgent.mockRestore();
  }
});
