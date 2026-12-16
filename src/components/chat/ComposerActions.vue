<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from "vue";
import { locale, t } from "../../i18n";
import { ipcInvoke } from "../../services/ipc";
import { getLocusRuntime } from "../../services/locusRuntime";
import { pluginListInstalled, type PluginComposerAction, type PluginInstallScope } from "../../services/plugin";
import type { WorkspaceRef } from "../../services/project";

const props = defineProps<{
  workspaceRef: WorkspaceRef;
  sessionId: string | null;
  draftKey?: string;
  model: string;
  text: string;
  textarea: () => HTMLTextAreaElement | null;
  disabled?: boolean;
}>();

type Action = PluginComposerAction & {
  pluginId: string;
  pluginName: string;
  scope: PluginInstallScope;
  key: string;
};

const actions = shallowRef<Action[]>([]);
const pending = ref("");
const notice = ref("");
const undo = shallowRef<{ before: string; after: string; start: number; end: number } | null>(null);
let revision = 0;
let listing = 0;
let disposed = false;
let unsub: (() => void) | undefined;
let timer: ReturnType<typeof setTimeout> | undefined;
const runtime = getLocusRuntime();
const workspaceKey = computed(() => JSON.stringify([
  props.workspaceRef.checkoutId, props.workspaceRef.expectedGeneration, props.workspaceRef.expectedMaterializationEpoch,
]));
const supported = computed(() => /^(openai\/|openrouter\/|claude_code\/|locus-server\/|[^/]+$)/.test(props.model));

function message(text = "") {
  clearTimeout(timer);
  notice.value = text;
  if (text) timer = setTimeout(() => { notice.value = ""; }, 5500);
}

function reset() {
  revision++;
  pending.value = "";
  undo.value = null;
  message();
}

async function reload() {
  const id = ++listing;
  reset();
  actions.value = [];
  if (runtime.kind !== "tauri") return;
  try {
    const plugins = await pluginListInstalled(props.workspaceRef);
    if (disposed || listing !== id) return;
    const next: Action[] = [];
    for (const plugin of plugins) {
      if (!plugin.enabled) continue;
      for (const item of plugin.composerActions ?? []) {
        if (item.kind !== "rewrite" && !(item.kind === "voiceTyping" && /Windows/i.test(navigator.userAgent))) continue;
        next.push({ ...item, scope: plugin.scope, pluginId: plugin.id, pluginName: plugin.name,
          key: [plugin.scope, plugin.id, item.id].join("/") });
      }
    }
    actions.value = next;
  } catch (error) {
    if (!disposed && listing === id) console.warn("[composer] plugin list unavailable", error);
  }
}

onMounted(async () => {
  void reload();
  if (runtime.kind !== "tauri") return;
  try {
    const release = await runtime.subscribe("plugins-changed", reload);
    if (disposed) release();
    else unsub = release;
  } catch (error) {
    console.warn("[composer] plugin events unavailable", error);
  }
});
watch(workspaceKey, reload, { flush: "sync" });
watch([() => props.sessionId, () => props.draftKey, () => props.model, () => props.disabled], reset, { flush: "sync" });
watch(() => props.text, text => {
  if (undo.value?.after !== text) undo.value = null;
  if (pending.value) {
    reset();
    if (text) message(t("chat.composerAction.changed"));
  }
}, { flush: "sync" });
onBeforeUnmount(() => {
  disposed = true;
  unsub?.();
  reset();
});

function label(action: Action) {
  return locale.value === "en" && action.labelEn ? action.labelEn : action.label;
}

function hint(action: Action) {
  const name = label(action) + " · " + action.pluginName;
  if (action.kind === "voiceTyping") return name + " · " + t("chat.composerAction.voice");
  if (pending.value === action.key) return t("chat.composerAction.discard");
  if (!supported.value) return t("chat.composerAction.model");
  if (!props.text.trim()) return t("chat.composerAction.empty");
  return name + " · " + t("chat.composerAction.rewrite", props.model);
}

// Use the real input event so attachments, draft persistence and autosizing follow normal typing.
function replaceRange(el: HTMLTextAreaElement, start: number, end: number, replacement: string) {
  el.setRangeText(replacement, start, end, "end");
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

function restore() {
  const saved = undo.value;
  const el = props.textarea();
  if (!saved || !el || el.disabled || el.value !== saved.after) return;
  reset();
  replaceRange(el, 0, el.value.length, saved.before);
  el.focus();
  el.setSelectionRange(saved.start, saved.end);
}

async function invoke(action: Action) {
  const el = props.textarea();
  if (!el || el.disabled || props.disabled) return;
  if (pending.value) {
    if (pending.value === action.key) reset();
    return;
  }
  message();
  const request = ++revision;
  el.focus({ preventScroll: true });
  if (action.kind === "voiceTyping") {
    if (el.ownerDocument.activeElement !== el) return;
    try {
      await ipcInvoke("composer_voice_typing");
    } catch {
      if (request === revision) message(t("chat.composerAction.voiceError"));
    }
    return;
  }

  const before = el.value;
  const start = el.selectionStart;
  const end = el.selectionEnd;
  const from = start === end ? 0 : start;
  const to = start === end ? before.length : end;
  const text = before.slice(from, to);
  if (!text.trim() || !supported.value) return;
  if (Array.from(text).length > 32000) return message(t("chat.composerAction.long"));
  pending.value = action.key;
  try {
    const result = (await ipcInvoke<string>("composer_rewrite", {
      workspaceRef: props.workspaceRef, model: props.model, scope: action.scope,
      pluginId: action.pluginId, actionId: action.id, text,
    })).trim();
    if (request !== revision || props.textarea() !== el || el.disabled || el.value !== before) return;
    pending.value = "";
    if (!result) return message(t("chat.composerAction.failed"));
    if (result === text.trim()) return message(t("chat.composerAction.same"));
    const replacement = text.slice(0, text.length - text.trimStart().length) + result + text.slice(text.trimEnd().length);
    replaceRange(el, from, to, replacement);
    undo.value = { before, after: el.value, start, end };
  } catch (error) {
    if (request === revision) {
      const reason = (error as { message?: string })?.message;
      message([t("chat.composerAction.failed"), reason?.slice(0, 180)].filter(Boolean).join(" "));
    }
  } finally {
    if (request === revision) pending.value = "";
  }
}
</script>

<template>
  <div v-if="actions.length" class="composer-actions">
    <span v-if="notice" class="action-notice" role="status">{{ notice }}</span>
    <button
      v-if="undo && !pending" class="action undo" type="button" :disabled="disabled"
      :title="t('chat.composerAction.undo')" :aria-label="t('chat.composerAction.undo')"
      @mousedown.prevent @click="restore"
    >
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m9 5-6 6 6 6M3 11h12a6 6 0 0 1 6 6v2"/></svg>
    </button>
    <button
      v-for="action in actions" :key="action.key" class="action" type="button"
      :class="{ working: pending === action.key }"
      :aria-label="pending === action.key ? t('chat.composerAction.discard') : label(action)"
      :title="hint(action)" :aria-busy="pending === action.key"
      :disabled="disabled || (!!pending && pending !== action.key) || (action.kind === 'rewrite' && (!text.trim() || !supported))"
      @mousedown.prevent @click="invoke(action)"
    >
      <svg v-if="pending === action.key" class="spinner" viewBox="0 0 24 24" aria-hidden="true">
        <path d="M21 12a9 9 0 1 1-9-9"/>
      </svg>
      <svg v-else-if="action.kind === 'voiceTyping'" viewBox="0 0 24 24" aria-hidden="true">
        <rect x="9" y="2" width="6" height="13" rx="3"/><path d="M5 10v2a7 7 0 0 0 14 0v-2M12 19v3M9 22h6"/>
      </svg>
      <svg v-else viewBox="0 0 24 24" aria-hidden="true">
        <path d="m10 4 2.5 7L19 13.5 12.5 16 10 22l-2.5-6L1 13.5 7.5 11zM19 2v6m-3-3h6"/>
      </svg>
    </button>
  </div>
</template>

<style scoped>
.composer-actions { position: relative; display: flex; align-items: center; gap: 4px; }
.action {
  display: grid; place-items: center; width: 28px; height: 28px; padding: 0;
  background: transparent; border: none; border-radius: 6px; cursor: pointer;
  color: var(--text-secondary); transition: background .12s, color .12s;
}
.action:enabled:hover, .action:focus-visible { background: var(--hover-bg, #8882); color: var(--text-color); }
.action:disabled { cursor: default; opacity: .45; }
.action.working, .action.undo { color: var(--accent-color, #8e97ff); }
.action svg { width: 17px; height: 17px; fill: none; stroke: currentColor; stroke-width: 1.75; stroke-linecap: round; stroke-linejoin: round; }
.action-notice {
  position: absolute; z-index: 5; bottom: 35px; right: 0; width: max-content;
  max-width: min(300px, 55vw); padding: 6px 10px; font-size: 12px; line-height: 1.5;
  overflow-wrap: anywhere; border-radius: 6px; border: 1px solid var(--border-color);
  background: var(--panel-bg); color: var(--text-color); box-shadow: 0 3px 10px #0002;
}
@media (prefers-reduced-motion: no-preference) {
  .spinner { animation: spin .9s linear infinite; }
}
@keyframes spin { to { transform: rotate(360deg); } }
</style>
