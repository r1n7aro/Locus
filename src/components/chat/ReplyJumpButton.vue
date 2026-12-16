<script setup lang="ts">
import { computed, ref, watchPostEffect } from "vue";
import { locale } from "../../i18n";
import type { ChatPluginAction } from "./useChatPluginActions";

const props = defineProps<{
  action: ChatPluginAction;
  scrollElement: HTMLElement;
  partKey: string;
}>();
const emit = defineEmits<{ jump: [scrollTop: number] }>();
const label = computed(() => locale.value === "en" && props.action.labelEn
  ? props.action.labelEn : props.action.label);
const visible = ref(false);
const topInset = 16;

// Streaming and static Markdown renderers can replace each other with the same
// segment key. Re-resolve the element after a handoff, including on click.
function offset(el: HTMLElement, key: string, cached?: HTMLElement | null) {
  const target = cached && el.contains(cached) && cached.dataset.renderPartKey === key
    ? cached
    : el.querySelector<HTMLElement>(`[data-render-part-scope="history"][data-render-part-kind="text"][data-render-part-key="${CSS.escape(key)}"]`);
  const rect = target?.getBoundingClientRect();
  const delta = rect && rect.height > 0 && el.clientHeight > 0
    ? rect.top - el.getBoundingClientRect().top : 0;
  return { target, delta };
}

watchPostEffect((cleanup) => {
  const el = props.scrollElement;
  const key = props.partKey;
  let target: HTMLElement | null = null;
  function measure() {
    const result = offset(el, key, target);
    target = result.target;
    visible.value = result.delta < -1;
  }
  measure();
  el.addEventListener("scroll", measure, { passive: true });
  const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
  observer?.observe(el);
  if (el.firstElementChild) observer?.observe(el.firstElementChild);
  cleanup(() => {
    el.removeEventListener("scroll", measure);
    observer?.disconnect();
  });
});

function jump() {
  const el = props.scrollElement;
  const { delta } = offset(el, props.partKey);
  if (delta < -1) emit("jump", Math.max(0, el.scrollTop + delta - topInset));
  visible.value = false;
}
</script>

<template>
  <button v-if="visible" type="button" class="reply-jump" :title="label" :aria-label="label"
    @mousedown.prevent @click="jump">
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M5 4h14M12 20V8m-6 6 6-6 6 6" />
    </svg>
  </button>
</template>

<style scoped>
.reply-jump {
  position: absolute;
  z-index: 3;
  bottom: 10px;
  right: max(14px, calc((100% - var(--chat-workspace-content-max-width, 980px)) / 2 + 14px));
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  padding: 0;
  cursor: pointer;
  border-radius: 50%;
  border: 1px solid var(--border-color);
  color: var(--text-color);
  background: var(--panel-bg);
  box-shadow: 0 2px 6px #0002;
}
.reply-jump:hover, .reply-jump:focus-visible {
  color: var(--accent-color);
  border-color: currentColor;
}
.reply-jump svg {
  width: 17px;
  height: 17px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
</style>
