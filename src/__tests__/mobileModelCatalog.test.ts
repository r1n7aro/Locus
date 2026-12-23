// @vitest-environment jsdom
import { createPinia, setActivePinia } from "pinia";
import { createApp, h, nextTick } from "vue";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ModelEffortSelector from "../components/ModelEffortSelector.vue";
import { catalogIncomplete, loadModelCatalog } from "../mobile/models";
import { useModelStore } from "../stores/model";

const ipc = vi.hoisted(() => vi.fn());
vi.mock("../services/ipc", () => ({ ipcInvoke: ipc }));

const original = ["6.1-terra", "6.1-sol", "6-astra", "6-sol", "6-luna", "5.6-luna"];
const updated = ["6.3-astra", "6.2-astra", "6.2-sol", ...original];
let desktop: string[];
let signedIn: boolean;
let offline: boolean;

beforeEach(async () => {
  setActivePinia(createPinia());
  desktop = original;
  signedIn = true;
  offline = false;
  ipc.mockReset().mockImplementation(async (command: string) => {
    switch (command) {
      case "get_auth_status": return { authenticated: false, hasApiKey: false };
      case "get_claude_connection": return { remote: null };
      case "get_claude_code_models":
      case "get_providers":
      case "get_custom_provider_catalog": return [];
      case "codex_status": return { authenticated: signedIn };
      case "get_codex_available_models":
        if (offline) throw new Error("disconnected");
        return desktop.map((slug) => ({ id: "openai/gpt-" + slug, provider: "openai_codex" }));
      case "get_model_defaults": return { mainModel: "openai/gpt-6.1-terra" };
      case "get_agent_model_preferences":
      case "get_codex_model_config": return {};
      default: return false;
    }
  });
  await loadModelCatalog({ refresh: true });
  ipc.mockClear();
});

afterEach(() => vi.restoreAllMocks());

describe("mobile provider sync", () => {
  it("picks up the desktop subscription on open without changing the active choice", async () => {
    const models = useModelStore();
    expect(models.availableModels).toHaveLength(6);
    models.selectedModelId = "openai/gpt-6-luna";
    desktop = updated;
    const host = document.createElement("div");
    document.body.append(host);
    const select = vi.fn();
    const app = createApp({
      render: () => h(ModelEffortSelector, {
        models: models.availableModels, selectedId: models.selectedModelId, effort: "high",
        onOpen: () => loadModelCatalog({ pickerOpened: true }), onSelectModel: select,
      }),
    });
    app.mount(host);
    try {
      host.querySelector("button")!.click();
      await nextTick();
      await loadModelCatalog();
      await nextTick();
      const buttons = document.querySelectorAll<HTMLButtonElement>(".model-effort-model-panel button");
      expect(models.availableModels).toHaveLength(9);
      expect(models.selectedModelId).toBe("openai/gpt-6-luna");
      expect(ipc).toHaveBeenCalledWith("get_codex_available_models", { forceRefresh: false });
      expect(ipc.mock.calls.some(([cmd]) => cmd === "get_last_model")).toBe(false);
      const astra = [...buttons].find((button) => button.textContent?.includes("GPT-6.3 Astra"));
      expect(astra).toBeDefined();
      astra!.click();
      expect(select).toHaveBeenCalledWith("openai/gpt-6.3-astra");
    } finally {
      app.unmount();
      host.remove();
    }
  });

  it("keeps a valid list on a dropped request, retries, and respects logout", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const models = useModelStore();
    const cached = models.availableModels.map((model) => model.id);
    offline = true;
    await loadModelCatalog({ pickerOpened: true });
    expect(catalogIncomplete.value).toBe(true);
    expect(models.availableModels.map((model) => model.id)).toEqual(cached);
    offline = false;
    desktop = updated;
    await loadModelCatalog();
    expect(catalogIncomplete.value).toBe(false);
    expect(models.availableModels[0]?.id).toBe("openai/gpt-6.3-astra");
    signedIn = false;
    await loadModelCatalog({ pickerOpened: true });
    expect(models.availableModels).toEqual([]);
  });

  it("shares simultaneous opens and runs a reconnect refresh afterwards", async () => {
    const opening = loadModelCatalog({ pickerOpened: true });
    expect(loadModelCatalog({ pickerOpened: true })).toBe(opening);
    expect(loadModelCatalog({ refresh: true })).toBe(opening);
    await opening;
    expect(ipc.mock.calls.filter(([cmd]) => cmd === "get_codex_available_models")).toHaveLength(2);
  });
});
