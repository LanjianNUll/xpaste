<script lang="ts">
/**
 * 缩略图轻量 LRU 缓存（最多 80 张 240px 缩略图，总占用仅几 MB），
 * 避免上下滚动或切换筛选时反复跨 IPC 重编 PNG。
 */
const THUMB_CACHE_LIMIT = 80;
const thumbCache = new Map<string, string>();

function getCachedThumb(key: string): string | undefined {
  const value = thumbCache.get(key);
  if (value !== undefined) {
    thumbCache.delete(key);
    thumbCache.set(key, value);
  }
  return value;
}

function setCachedThumb(key: string, value: string): void {
  if (thumbCache.has(key)) {
    thumbCache.delete(key);
  } else if (thumbCache.size >= THUMB_CACHE_LIMIT) {
    const oldest = thumbCache.keys().next().value;
    if (oldest !== undefined) thumbCache.delete(oldest);
  }
  thumbCache.set(key, value);
}
</script>

<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from "vue";
import { getClipboardImage } from "@/services/api";
import type { ItemSource } from "@/types";

const props = defineProps<{
  itemId: number;
  alt?: string;
  /** 数据来源：收藏快照的缩略图要从 favorites 表读取。 */
  source?: ItemSource;
}>();

const containerRef = ref<HTMLElement | null>(null);
const imageUrl = ref("");
const isVisible = ref(false);
let observer: IntersectionObserver | null = null;
let releaseTimer: number | null = null;
let requestVersion = 0;

function cacheKey(): string {
  return `${props.source ?? "history"}:${props.itemId}`;
}

async function loadImage() {
  const key = cacheKey();
  const cached = getCachedThumb(key);
  if (cached) {
    imageUrl.value = cached;
    return;
  }
  if (imageUrl.value) return;
  const currentVersion = ++requestVersion;
  try {
    const data = await getClipboardImage(props.itemId, true, props.source);
    if (currentVersion === requestVersion && data) {
      const url = `data:image/png;base64,${data}`;
      setCachedThumb(key, url);
      imageUrl.value = url;
    }
  } catch {
    if (currentVersion === requestVersion) {
      imageUrl.value = "";
    }
  }
}

function scheduleRelease() {
  if (releaseTimer != null) window.clearTimeout(releaseTimer);
  releaseTimer = window.setTimeout(() => {
    requestVersion += 1;
    imageUrl.value = "";
  }, 1500);
}

watch(
  () => [props.itemId, props.source] as const,
  () => {
    requestVersion += 1;
    imageUrl.value = "";
    if (isVisible.value) {
      void loadImage();
    }
  }
);

onMounted(() => {
  observer = new IntersectionObserver(
    ([entry]) => {
      isVisible.value = entry.isIntersecting;
      if (entry.isIntersecting) {
        if (releaseTimer != null) window.clearTimeout(releaseTimer);
        void loadImage();
      } else {
        scheduleRelease();
      }
    },
    { rootMargin: "120px" }
  );
  if (containerRef.value) observer.observe(containerRef.value);
});

onBeforeUnmount(() => {
  requestVersion += 1;
  observer?.disconnect();
  if (releaseTimer != null) window.clearTimeout(releaseTimer);
  imageUrl.value = "";
});
</script>

<template>
  <span ref="containerRef" class="lazy-clipboard-image" v-bind="$attrs">
    <img v-if="imageUrl" :src="imageUrl" :alt="alt ?? '剪贴板图片'" class="lazy-img" loading="lazy" />
    <span v-else class="lazy-placeholder" aria-hidden="true"></span>
  </span>
</template>

<style scoped>
.lazy-clipboard-image {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  background: var(--image-bg);
}

.lazy-img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

.lazy-placeholder {
  width: 100%;
  height: 100%;
  background: var(--card-inset);
}
</style>
