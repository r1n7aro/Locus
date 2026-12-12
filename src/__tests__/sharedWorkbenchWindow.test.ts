// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  createSharedDetachedWorkbenchWindow,
  removeSharedWorkbenchWindowHost,
  sharedWorkbenchWindowHosts,
} from "../services/sharedWorkbenchWindow";

const getByLabel = vi.hoisted(() => vi.fn());

vi.mock("@tauri-apps/api/core", async importOriginal => ({
  ...await importOriginal<typeof import("@tauri-apps/api/core")>(),
  invoke: vi.fn(),
}));
vi.mock("@tauri-apps/api/webviewWindow", () => ({ WebviewWindow: { getByLabel } }));
vi.mock("../services/workbenchWindow", () => ({
  detachedWindowGeometry: () => ({ x: 40, y: 50, width: 800, height: 600 }),
  registerWorkbenchAuxWindow: vi.fn(),
  recordWorkbenchWindowMetric: vi.fn(),
}));
vi.mock("../services/workState", () => ({
  ensureWorkWindow: vi.fn(),
  scheduleWorkStateCaptureForEvent: vi.fn(),
}));

afterEach(async () => {
  for (const host of [...sharedWorkbenchWindowHosts]) {
    await removeSharedWorkbenchWindowHost(host.label, false);
  }
  document.body.replaceChildren();
  vi.restoreAllMocks();
  vi.clearAllMocks();
  vi.useRealTimers();
});

it.each([
  { engine: "WebKit", prebuilt: false },
  { engine: "WebView2", prebuilt: true },
])("waits for the native window in the order required by $engine", async ({ prebuilt }) => {
  vi.useFakeTimers();
  vi.mocked(invoke).mockResolvedValueOnce(prebuilt);
  getByLabel.mockResolvedValue({
    isVisible: async () => false,
    setPosition: vi.fn(),
    setSize: vi.fn(),
  });
  const frame = document.createElement("iframe");
  document.body.append(frame);
  const open = vi.spyOn(window, "open").mockReturnValue(frame.contentWindow);

  const { label } = await createSharedDetachedWorkbenchWindow("token", { x: 40, y: 50 });
  expect(invoke).toHaveBeenCalledWith("prepare_shared_workbench_window", { label });
  expect(getByLabel).toHaveBeenCalledWith(label);
  if (prebuilt) expect(getByLabel).toHaveBeenCalledBefore(open);
  else expect(open).toHaveBeenCalledBefore(getByLabel);
  expect(frame.contentDocument?.body.firstElementChild?.getAttribute("data-locus-shared-workbench-host")).toBe(label);
});
