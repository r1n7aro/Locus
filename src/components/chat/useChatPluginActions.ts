import { computed, onBeforeUnmount, onMounted, shallowRef, watch } from "vue";
import { getLocusRuntime } from "../../services/locusRuntime";
import { pluginListInstalled, type PluginComposerAction, type PluginInstallScope } from "../../services/plugin";
import type { WorkspaceRef } from "../../services/project";

export type ChatPluginAction = PluginComposerAction & {
  pluginId: string;
  pluginName: string;
  scope: PluginInstallScope;
  key: string;
};

// One plugin subscription per chat pane, shared by the transcript and editor.
export function useChatPluginActions(workspace: () => WorkspaceRef | null | undefined) {
  const actions = shallowRef<ChatPluginAction[]>([]);
  let listing = 0;
  let disposed = false;
  let unsub: (() => void) | undefined;
  const runtime = getLocusRuntime();
  const workspaceKey = computed(() => {
    const ref = workspace();
    return JSON.stringify([ref?.checkoutId, ref?.expectedGeneration, ref?.expectedMaterializationEpoch]);
  });
  async function reload() {
    const id = ++listing;
    const workspaceRef = workspace();
    actions.value = [];
    if (!workspaceRef || runtime.kind !== "tauri") return;
    try {
      const plugins = await pluginListInstalled(workspaceRef);
      if (disposed || listing !== id) return;
      const next: ChatPluginAction[] = [];
      for (const plugin of plugins) {
        if (!plugin.enabled) continue;
        for (const item of plugin.composerActions ?? []) {
          const voice = item.kind === "voiceTyping" && /Windows/i.test(navigator.userAgent);
          if (item.kind !== "jumpToReply" && item.kind !== "rewrite" && !voice) continue;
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
  onBeforeUnmount(() => {
    disposed = true;
    unsub?.();
  });

  return {
    editorActions: computed(() => actions.value.filter(a => a.kind !== "jumpToReply")),
    replyAction: computed(() => actions.value.find(a => a.kind === "jumpToReply")),
  };
}
