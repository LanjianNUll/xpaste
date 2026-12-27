<script setup lang="ts">
import { ref, onMounted, onBeforeUnmount, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { StarFilled } from "@element-plus/icons-vue";
import type { ClipboardItem } from "@/types";
import {
  fetchFavorites,
  removeFavorite,
  setClipboard,
  subscribeClipboardUpdates
} from "@/services/api";
import {
  formatSmartTime,
  itemTypeLabel,
  previewClipboardImage,
  safeCssColor,
  shortPreview
} from "@/utils/clipboardFormat";
import HighlightedText from "@/components/HighlightedText.vue";
import LazyClipboardImage from "@/components/LazyClipboardImage.vue";

const query = ref("");
const items = ref<ClipboardItem[]>([]);
const loading = ref(false);

const debounceHandle = ref<number | null>(null);
const unlistenHandle = ref<(() => void) | null>(null);
let loadRequestId = 0;

/** 收藏列表展示的是收藏时间（后端把 favorited_at 映射到 createdAt）。 */
async function loadFavorites() {
  const requestId = ++loadRequestId;
  loading.value = true;
  try {
    const result = await fetchFavorites(query.value);
    if (requestId === loadRequestId) {
      items.value = result;
    }
  } catch {
    if (requestId === loadRequestId) {
      ElMessage.error("加载收藏失败，请稍后重试。");
    }
  } finally {
    if (requestId === loadRequestId) {
      loading.value = false;
    }
  }
}

function scheduleLoad() {
  if (debounceHandle.value != null) {
    window.clearTimeout(debounceHandle.value);
  }
  debounceHandle.value = window.setTimeout(() => {
    debounceHandle.value = null;
    void loadFavorites();
  }, 300);
}

async function handleItemClick(item: ClipboardItem) {
  try {
    await setClipboard(item.id, "favorite");
    ElMessage.success("已写入剪贴板，可直接粘贴。");
  } catch {
    ElMessage.error("写入剪贴板失败。");
  }
}

async function handleUnfavorite(item: ClipboardItem) {
  try {
    await ElMessageBox.confirm(
      "确定要移除这条收藏快照吗？如果原历史记录已被清空，移除后将无法恢复。",
      "取消收藏",
      {
        type: "warning",
        confirmButtonText: "移除",
        cancelButtonText: "取消"
      }
    );
  } catch {
    return;
  }

  try {
    await removeFavorite(item.id);
    ElMessage.success("已取消收藏");
    await loadFavorites();
  } catch {
    ElMessage.error("取消收藏失败。");
  }
}

async function handleImageClick(item: ClipboardItem) {
  await previewClipboardImage(item, "favorite", "收藏图片");
}

onMounted(async () => {
  await loadFavorites();
  try {
    unlistenHandle.value = await subscribeClipboardUpdates(() => {
      void loadFavorites();
    });
  } catch (err) {
    console.error("clipboard://updated listener failed for favorites", err);
  }
});

onBeforeUnmount(() => {
  if (debounceHandle.value != null) {
    window.clearTimeout(debounceHandle.value);
    debounceHandle.value = null;
  }
  unlistenHandle.value?.();
});

watch(query, scheduleLoad);
</script>

<template>
  <div class="content">
    <section class="panel">
      <div class="panel-header">
        <span>收藏列表</span>
        <div class="fav-toolbar">
          <el-input
            v-model="query"
            placeholder="搜索收藏..."
            clearable
            style="max-width: 240px"
          />
          <span style="font-size: 12px; color: var(--muted)">{{ items.length }} 条</span>
        </div>
      </div>
      <div class="panel-body" v-loading="loading && items.length === 0">
        <div
          v-for="item in items"
          :key="item.id"
          class="history-item"
          role="button"
          tabindex="0"
          @click="handleItemClick(item)"
          @keydown.enter.prevent="handleItemClick(item)"
        >
          <div class="history-meta">
            <span>{{ itemTypeLabel(item) }}</span>
            <span class="history-meta-right">
              <button
                type="button"
                class="fav-star-btn is-favorited"
                title="取消收藏"
                @click.stop="handleUnfavorite(item)"
              >
                <el-icon :size="14"><StarFilled /></el-icon>
              </button>
              <span
                v-if="item.sourceDevice"
                class="source-device"
                :title="`这一条来自 ${item.sourceDevice}`"
              >{{ item.sourceDevice }}</span>
              <span>{{ formatSmartTime(item.createdAt) }}</span>
              <button
                v-if="item.format === 'image'"
                type="button"
                class="inline-preview-btn"
                title="放大查看原图"
                @click.stop="handleImageClick(item)"
              >
                预览
              </button>
            </span>
          </div>
          <div v-if="item.format === 'image'" class="history-image-preview">
            <LazyClipboardImage :item-id="item.id" source="favorite" class="thumbnail" alt="预览" />
          </div>
          <div v-else-if="item.format === 'color'" class="history-preview color-preview-row">
            <span
              v-if="safeCssColor(item.color || item.text)"
              class="inline-color-swatch"
              :style="{ backgroundColor: safeCssColor(item.color || item.text) ?? undefined }"
            />
            <HighlightedText :text="shortPreview(item)" :keyword="query" />
          </div>
          <div v-else class="history-preview">
            <HighlightedText :text="shortPreview(item)" :keyword="query" />
          </div>
        </div>
        <el-empty
          v-if="!loading && items.length === 0"
          :description="query.trim() ? '没有匹配的收藏' : '暂无收藏，在剪贴板或快捷面板点亮 ☆ 即可收藏'"
        />
      </div>
    </section>
  </div>
</template>

<style scoped>
.source-device {
  max-width: 92px;
  padding: 1px 6px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  background: var(--hover-bg);
  border-radius: var(--radius-pill);
}

.fav-toolbar {
  display: flex;
  gap: 12px;
  align-items: center;
}

.inline-preview-btn {
  padding: 0 6px;
  border: 1px solid var(--stroke-strong);
  border-radius: var(--radius-xs);
  background: transparent;
  color: var(--accent);
  font-size: 11px;
  line-height: 18px;
  cursor: pointer;
}

.inline-preview-btn:hover {
  background: var(--hover-bg);
  border-color: var(--accent);
}

.color-preview-row {
  display: flex;
  align-items: center;
  gap: 8px;
}

.inline-color-swatch {
  width: 16px;
  height: 16px;
  border-radius: var(--radius-xs);
  border: 1px solid var(--stroke-strong);
  flex-shrink: 0;
}
</style>
