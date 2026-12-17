<script setup lang="ts">
import { ref, watch } from "vue";
import { t } from "../i18n";
import { downloadMedia, mediaRequest } from "./media";

const props = defineProps<{
  src: string;
  title: string;
  kind: "image" | "audio" | "video";
  mime?: string;
  size?: number;
  fullscreen?: boolean;
  transform?: string;
}>();
const emit = defineEmits<{ open: [src: string]; reload: [] }>();
const source = ref("");
const poster = ref("");
const percent = ref(0);
const failed = ref(false);
const attempt = ref(0);

watch(() => [props.src, props.size, props.mime, attempt.value] as const, ([src, size, mime], _, cleanup) => {
  failed.value = false;
  percent.value = 0;
  source.value = "";
  poster.value = "";
  const request = mediaRequest(src, size ?? 0, mime ?? "");
  if (!request) {
    source.value = src;
    return;
  }
  poster.value = request.poster ?? "";
  const controller = new AbortController();
  let objectUrl: string | undefined;
  cleanup(() => {
    controller.abort();
    if (objectUrl) URL.revokeObjectURL(objectUrl);
  });
  void downloadMedia(request, controller.signal, value => { percent.value = value; }).then(blob => {
    if (controller.signal.aborted) return;
    objectUrl = URL.createObjectURL(blob);
    source.value = objectUrl;
  }).catch(() => {
    if (controller.signal.aborted) return;
    controller.abort();
    failed.value = true;
  });
}, { immediate: true });

function retry() {
  if (props.fullscreen) attempt.value++;
  else emit("reload"); // Request a new desktop blob if its lease expired.
}
</script>

<template>
  <div v-if="failed || !source" class="m-media-status" :class="{ overlay: fullscreen }" @pointerdown.stop>
    <template v-if="failed">
      <span role="alert">{{ t(kind === "image" ? "mobile.image.failed" : "mobile.media.failed") }}</span>
      <button class="m-text-button" type="button" @click="retry">{{ t("mobile.media.retry") }}</button>
    </template>
    <template v-else>
      <progress :value="percent" max="100" :aria-label="t('mobile.common.loading')" />
      <span>{{ t("mobile.common.loading") }} {{ percent }}%</span>
    </template>
  </div>
  <img
    v-if="!source && poster"
    :class="fullscreen ? 'm-image-stage-img' : 'm-doc-image'"
    :style="{ transform }"
    :src="poster"
    alt=""
    draggable="false"
    @error="poster = ''"
  >
  <template v-if="source && !failed">
    <img
      v-if="fullscreen"
      :key="attempt"
      class="m-image-stage-img"
      :src="source"
      :alt="title"
      :style="{ transform }"
      draggable="false"
      @error="failed = true"
    >
    <button
      v-else-if="kind === 'image'"
      class="m-doc-image-button"
      type="button"
      :aria-label="t('mobile.image.open')"
      @click="emit('open', source)"
    >
      <img class="m-doc-image" :src="source" :alt="title" decoding="async" @error="failed = true">
    </button>
    <video v-else-if="kind === 'video'" class="m-doc-image" :src="source" controls playsinline @error="failed = true" />
    <audio v-else class="m-doc-image" :src="source" controls @error="failed = true" />
  </template>
</template>

<style scoped>
.m-media-status {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 10px;
  min-height: 40px;
  font-size: 13px;
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}
.m-media-status.overlay {
  position: absolute;
  inset: auto 12px calc(12px + env(safe-area-inset-bottom));
  z-index: 1;
  padding: 4px 10px;
  border-radius: 10px;
  color: #eee;
  background: rgb(20 20 24 / 85%);
}
progress {
  flex: 1;
  min-width: 0;
  max-width: 180px;
  accent-color: var(--accent-color);
}
</style>
