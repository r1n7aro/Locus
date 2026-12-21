<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue";
import { t } from "../i18n";
import {
  anthropicRateLimits, codexRateLimits, codexRetryAuth, codexStatus, getAuthStatus,
  type CodexStatus,
} from "../services/auth";
import { normalizeAppError } from "../services/errors";
import { useAuthStore } from "../stores/auth";
import { useModelStore } from "../stores/model";
import { normalizeAnthropicQuota, normalizeCodexQuota, emptyCodexQuota, emptyAnthropicQuota } from "../utils/providerQuota";
import { formatAnthropicQuotaWindowLabel, formatQuotaReset, formatQuotaWindowLabel } from "../utils/quotaLabels";

const props = defineProps<{ connected: boolean; refreshToken: number; canRetry: boolean }>();
const emit = defineEmits<{ close: []; reconnect: [] }>();
const auth = useAuthStore();
const models = useModelStore();
const status = ref<CodexStatus | null>(null);
const codex = ref(emptyCodexQuota());
const claude = ref(emptyAnthropicQuota());
const error = ref("");
const claudeError = ref("");
const busy = ref(false);
const retrying = ref(false);
const timedOut = ref(false);
let generation = 0;
let timer: ReturnType<typeof setTimeout> | undefined;

const accounts = computed(() => [
  {
    name: "ChatGPT", plan: codex.value.planType, updated: codex.value.fetchedAtMs,
    windows: codex.value.windows.map(w => ({ ...w, label: formatQuotaWindowLabel(w) })),
    error: error.value, loaded: codex.value.loaded,
  },
  ...(!claude.value.loaded && !claudeError.value ? [] : [{
    name: "Claude", plan: null, updated: claude.value.fetchedAtMs,
    windows: claude.value.windows.map(w => ({ ...w, label: formatAnthropicQuotaWindowLabel(w) })),
    error: claudeError.value, loaded: claude.value.loaded,
  }]),
]);

async function loadClaude(id: number) {
  try {
    const current = await getAuthStatus();
    if (id !== generation) return;
    if (!current.authenticated) {
      claude.value = emptyAnthropicQuota();
      return;
    }
    const response = await anthropicRateLimits();
    if (id === generation) claude.value = normalizeAnthropicQuota(response);
  } catch (cause) {
    if (id === generation) claudeError.value = normalizeAppError(cause).message;
  }
}

function applyStatus(current: CodexStatus) {
  if (!current.authenticated || current.accountId !== status.value?.accountId) codex.value = emptyCodexQuota();
  status.value = current;
  auth.applyCodexStatus(current);
}

async function loadCodex(id: number, manual: boolean, retry: boolean) {
  try {
    const current = retry ? await codexRetryAuth() : await codexStatus();
    if (id !== generation) return;
    applyStatus(current);
    if (!current.authenticated || current.validationFailed) return;
    // A quota failure must not prevent recovery of the model list (or vice versa).
    const results = await Promise.allSettled([
      codexRateLimits().then(response => {
        if (id === generation) codex.value = normalizeCodexQuota(response);
      }),
      manual ? models.loadCodexAvailableModels(true, { preserveOnError: true }) : Promise.resolve(),
    ]);
    if (id !== generation) return;
    const failed = results.find(result => result.status === "rejected");
    if (failed) throw failed.reason;
  } catch (cause) {
    if (id !== generation) return;
    error.value = normalizeAppError(cause).message;
    // Fetching usage can itself trip validation. Reveal the retry action immediately.
    const latest = await codexStatus().catch(() => null);
    if (id === generation && latest) applyStatus(latest);
  }
}

async function refresh(manual = false, retry = false) {
  if (!props.connected || busy.value || (retry && !props.canRetry)) return;
  const id = ++generation;
  busy.value = true;
  retrying.value = retry;
  timedOut.value = false;
  error.value = claudeError.value = "";
  timer = setTimeout(() => {
    generation++;
    busy.value = retrying.value = false;
    timedOut.value = true;
  }, 20_000);
  await Promise.all([loadCodex(id, manual, retry), loadClaude(id)]);
  if (id !== generation) return;
  clearTimeout(timer);
  busy.value = retrying.value = false;
}

function invalidate() {
  generation++;
  clearTimeout(timer);
  busy.value = retrying.value = false;
}
watch(() => [props.connected, props.refreshToken] as const, () => {
  if (!props.connected || !retrying.value) invalidate();
  if (props.connected) void refresh();
}, { immediate: true });
const poll = setInterval(() => {
  if (!document.hidden && !timedOut.value) void refresh();
}, 60_000);
onBeforeUnmount(() => {
  clearInterval(poll);
  invalidate();
});
</script>

<template>
  <div class="m-sheet-backdrop" @click.self="emit('close')">
    <section class="m-sheet m-subscription" role="dialog" aria-modal="true" aria-labelledby="subscription-title">
      <header>
        <strong id="subscription-title">{{ t("mobile.subscription.title") }}</strong>
        <button type="button" class="m-icon-button" :aria-label="t('common.close')" @click="emit('close')">
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 7l10 10M17 7L7 17" /></svg>
        </button>
      </header>
      <article v-for="account in accounts" :key="account.name">
        <header>
          <strong>{{ account.name }} {{ account.plan }}</strong>
          <small v-if="account.updated">{{ t("mobile.subscription.updated", new Date(account.updated).toLocaleString()) }}</small>
        </header>
        <template v-if="account.name === 'ChatGPT'">
          <p v-if="status && !status.authenticated">{{ t("mobile.subscription.login") }}</p>
          <p v-else-if="status?.validationFailed" role="alert">
            {{ status.validationError || t("settings.codex.validationFailedHint") }}
            <br v-if="!canRetry" />
            {{ !canRetry ? t("mobile.subscription.control") : "" }}
          </p>
        </template>
        <div v-for="item in account.windows" :key="item.id" class="quota-window">
          <header>
            <span>{{ item.label }} · {{ t("settings.codex.quotaLabel") }}</span>
            <strong>{{ t("settings.codex.quotaPercent", Math.round(item.remainingPercent)) }}</strong>
          </header>
          <progress max="100" :value="item.remainingPercent" :aria-label="item.label" />
          <small v-if="item.resetsAt">{{ t("mobile.subscription.resets", formatQuotaReset(item.resetsAt)) }}</small>
        </div>
        <p v-if="account.name === 'ChatGPT' && codex.credits">
          {{ codex.credits.unlimited ? t("settings.codex.quotaCreditsUnlimited") : t("settings.codex.quotaCredits", codex.credits.balance ?? "—") }}
        </p>
        <p v-else-if="account.loaded && !account.windows.length">{{ t("settings.codex.quotaUnavailable") }}</p>
        <p v-if="account.error" role="alert">{{ account.error }}</p>
      </article>
      <p v-if="timedOut" role="alert">{{ t("mobile.subscription.timeout") }}</p>
      <footer>
        <button v-if="!connected || timedOut || (busy && !retrying)" type="button" class="m-pill-button" @click="emit('reconnect')">
          {{ t("mobile.connection.retry") }}
        </button>
        <button v-if="connected" type="button" class="m-pill-button" :disabled="busy" @click="refresh(true)">
          {{ busy ? t("settings.codex.quotaRefreshing") : t("mobile.common.refresh") }}
        </button>
        <button v-if="connected && canRetry && status?.authenticated" type="button" class="m-pill-button"
          :disabled="busy" @click="refresh(true, true)">
          {{ retrying ? t("settings.codex.retrying") : t("settings.codex.retryValidation") }}
        </button>
      </footer>
    </section>
  </div>
</template>

<style scoped>
.m-subscription {
  box-sizing: border-box;
  max-height: 85dvh;
  overflow-y: auto;
  padding: 8px 18px calc(16px + env(safe-area-inset-bottom));
  overflow-wrap: anywhere;
  font-size: 14px;
}
header, footer { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
#subscription-title { font-size: 17px; }
article { border-top: 1px solid var(--border-color); padding: 14px 0; }
small { color: var(--text-secondary); }
.quota-window { margin-top: 14px; }
progress { width: 100%; height: 8px; margin: 6px 0; display: block; accent-color: var(--accent-color); }
p { margin: 10px 0 0; }
[role="alert"] { color: var(--status-danger-fg); }
footer { margin-top: 8px; flex-wrap: wrap; }
footer button { flex: 1; min-height: 42px; }
</style>
