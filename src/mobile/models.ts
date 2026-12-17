import { ref } from "vue";
import { getCustomProviderCatalog } from "../services/model";
import { useAuthStore } from "../stores/auth";
import { useModelStore } from "../stores/model";

export const catalogLoading = ref(false);
export const catalogIncomplete = ref(false);
let initialized = false;
let pending: Promise<void> | null = null;
let reconnectQueued = false;

/** Refresh the desktop's current catalog without re-applying startup preferences
 * or forcing a network request when the desktop already has a fresh list. */
async function syncProviders(bootstrap: boolean) {
  const models = useModelStore();
  const auth = useAuthStore();
  const [failures, customLoaded] = await Promise.all([
    bootstrap ? auth.checkAuth() : auth.loadProviderStatus(),
    getCustomProviderCatalog().then(
      (providers) => { models.applyCustomProviders(providers); return true; },
      (error: unknown) => {
        console.warn("[remote] get_custom_provider_catalog:", error);
        return false;
      },
    ),
  ]);
  catalogIncomplete.value = failures.length > 0 || !customLoaded;
  if (failures.some((failure) => failure.target === "codex")) return;
  await models.loadCodexAvailableModels(false, { preserveOnError: true }).catch((error: unknown) => {
    console.warn("[remote] get_codex_available_models:", error);
    catalogIncomplete.value = true;
  });
}

/** What the desktop bootstrap loads for the model selector. Custom providers
 * come from their key-free catalog: a device cannot read the API keys. */
async function fetchModelCatalog(): Promise<void> {
  const modelStore = useModelStore();
  await Promise.all([
    modelStore.loadDebugMode(),
    modelStore.loadModelDefaults(),
    modelStore.loadLastModel(),
    modelStore.loadAgentModelPreferences(),
    modelStore.loadCodexFastMode(),
    modelStore.loadCodexModelConfig(),
    syncProviders(true),
  ]);
  modelStore.resolveSelectedModel(true);
  await modelStore.loadLastEffort();
}

/** Multiple mounted sessions share one request. A reconnect during a request
 * needs a fresh pass after the old connection's responses finish. */
export function loadModelCatalog(options: { refresh?: boolean; pickerOpened?: boolean } = {}): Promise<void> {
  if (pending) {
    if (options.refresh) reconnectQueued = true;
    return pending;
  }
  const full = !initialized || options.refresh;
  if (!full && !options.pickerOpened && !catalogIncomplete.value) return Promise.resolve();
  catalogLoading.value = true;
  pending = (async () => {
    do {
      const bootstrap = full || reconnectQueued;
      reconnectQueued = false;
      try {
        if (bootstrap) await fetchModelCatalog();
        else await syncProviders(false);
        initialized = true;
      } catch (error) {
        catalogIncomplete.value = true;
        console.warn("[remote] model catalog failed to load", error);
      }
    } while (reconnectQueued);
    catalogLoading.value = false;
    pending = null;
  })();
  return pending;
}
