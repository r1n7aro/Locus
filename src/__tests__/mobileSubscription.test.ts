// @vitest-environment jsdom
import { createPinia } from "pinia";
import { createApp, h, ref } from "vue";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import SubscriptionSheet from "../mobile/SubscriptionSheet.vue";
import { t } from "../i18n";

const ipc = vi.hoisted(() => vi.fn());
vi.mock("../services/ipc", () => ({ ipcInvoke: ipc }));
let failed: boolean;
let remaining: number;
let unmount: () => void;

beforeEach(() => {
  failed = false;
  remaining = 68;
  ipc.mockReset().mockImplementation(async (command: string) => {
    switch (command) {
      case "codex_status": return { authenticated: true, validationFailed: failed };
      case "codex_retry_auth":
        failed = false;
        return { authenticated: true };
      case "get_auth_status": return { authenticated: true };
      case "get_codex_available_models": return [];
      case "anthropic_rate_limits": return {
        windows: [{ limitId: "five_hour", usedPercent: 60, remainingPercent: 40 }],
      };
      case "codex_rate_limits": return {
        fetchedAtMs: Date.now(), rateLimits: {
          primary: { usedPercent: 100 - remaining, remainingPercent: remaining, windowMinutes: 300 },
          secondary: { usedPercent: 100, remainingPercent: 0, windowMinutes: 10080, resetsAt: 1797865200 },
        },
      };
      default: throw new Error(command);
    }
  });
});
afterEach(() => unmount());

function mount(canRetry: boolean) {
  const refreshToken = ref(0);
  const host = document.createElement("div");
  const app = createApp({ render: () => h(SubscriptionSheet, { connected: true, canRetry, refreshToken: refreshToken.value }) });
  app.use(createPinia()).mount(host);
  unmount = () => app.unmount();
  const button = (key: string) => [...host.querySelectorAll("button")].find(b => b.textContent?.trim() === t(key));
  return { host, button, refreshToken };
}

it("refreshes usage after wake, including zero remaining and Claude, without rotating credentials", async () => {
  const { host, refreshToken } = mount(true);
  await vi.waitFor(() => expect(host.textContent).toContain("68%"));
  expect([...host.querySelectorAll("progress")].map(p => p.value)).toEqual([68, 0, 40]);
  remaining = 27;
  refreshToken.value++;
  await vi.waitFor(() => expect(host.textContent).toContain("27%"));
  expect(ipc).not.toHaveBeenCalledWith("codex_retry_auth");
});

it("allows a failed subscription to be verified once and reloads both models and quota", async () => {
  failed = true;
  const { host, button } = mount(true);
  await vi.waitFor(() => expect(button("settings.codex.retryValidation")).toBeDefined());
  expect(ipc).not.toHaveBeenCalledWith("codex_rate_limits");
  const retry = button("settings.codex.retryValidation")!;
  retry.click();
  retry.click();
  await vi.waitFor(() => expect(host.textContent).toContain("68%"));
  expect(ipc.mock.calls.filter(([cmd]) => cmd === "codex_retry_auth")).toHaveLength(1);
  expect(ipc).toHaveBeenCalledWith("get_codex_available_models", { forceRefresh: true });
});

it("keeps read-only refresh available while withholding the control action", async () => {
  failed = true;
  const { host, button } = mount(false);
  await vi.waitFor(() => expect(host.textContent).toContain(t("mobile.subscription.control")));
  expect(button("settings.codex.retryValidation")).toBeUndefined();
  failed = false;
  button("mobile.common.refresh")!.click();
  await vi.waitFor(() => expect(host.textContent).toContain("68%"));
  expect(ipc).not.toHaveBeenCalledWith("codex_retry_auth");
});
