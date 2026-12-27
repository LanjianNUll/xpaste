<script setup lang="ts">
import { ref, onMounted, onBeforeUnmount } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { ArrowDown, Search } from "@element-plus/icons-vue";
import zhCn from "element-plus/dist/locale/zh-cn.mjs";
import type { ClipboardItem, DateRangeType } from "@/types";
import {
  fetchHistoryPage,
  clearHistory,
  deleteHistoryItem,
  deleteHistoryItems,
  deleteHistoryByCategory,
  getCategoryStats,
  setClipboard,
  subscribeClipboardUpdates,
  toggleFavorite
} from "@/services/api";
import {
  categoryLabel,
  formatDateTime,
  formatLabel,
  getFilterDateRange,
  normalizeSafeHttpUrl,
  previewClipboardImage,
  safeCssColor,
  shortPreview
} from "@/utils/clipboardFormat";
import LazyClipboardImage from "@/components/LazyClipboardImage.vue";

const filters = ref({
  dateRange: "today" as DateRangeType,
  customDateRange: [new Date(), new Date()] as [Date, Date],
  categories: [] as string[],
  keyword: ""
});

const items = ref<ClipboardItem[]>([]);
const selectedItems = ref<ClipboardItem[]>([]);
const loading = ref(false);
const pagination = ref({ currentPage: 1, pageSize: 20, total: 0 });
const categoryStats = ref<Array<[string, number]>>([]);
const tableRef = ref<{ setScrollTop: (top: number) => void } | null>(null);

const debounceHandle = ref<number | null>(null);
const unlistenHandle = ref<(() => void) | null>(null);
let loadRequestId = 0;

async function loadHistory() {
  const requestId = ++loadRequestId;
  loading.value = true;
  try {
    const range = getFilterDateRange(filters.value.dateRange, filters.value.customDateRange);
    const result = await fetchHistoryPage({
      startTs: range?.startTs,
      endTs: range?.endTs,
      keyword: filters.value.keyword,
      formats: [],
      categories: filters.value.categories,
      page: pagination.value.currentPage,
      pageSize: pagination.value.pageSize
    });
    if (requestId !== loadRequestId) return;

    // 删光当前页最后一条后自动回退到上一有效页，避免停在空页
    if (result.items.length === 0 && result.total > 0 && pagination.value.currentPage > 1) {
      const lastPage = Math.max(1, Math.ceil(result.total / pagination.value.pageSize));
      pagination.value.currentPage = Math.min(pagination.value.currentPage - 1, lastPage);
      void loadHistory();
      return;
    }

    items.value = result.items;
    pagination.value.total = result.total;

    await loadCategoryStats(requestId);
  } catch {
    if (requestId === loadRequestId) {
      ElMessage.error("加载历史记录失败");
    }
  } finally {
    if (requestId === loadRequestId) {
      loading.value = false;
    }
  }
}

async function loadCategoryStats(requestId: number) {
  try {
    const stats = await getCategoryStats();
    if (requestId === loadRequestId) {
      categoryStats.value = stats;
    }
  } catch (err) {
    console.error("加载分类统计信息失败", err);
  }
}

function debounceLoad() {
  if (debounceHandle.value != null) {
    window.clearTimeout(debounceHandle.value);
  }
  debounceHandle.value = window.setTimeout(() => {
    debounceHandle.value = null;
    reloadFromFirstPage();
  }, 300);
}

function handleSelectionChange(selection: ClipboardItem[]) {
  selectedItems.value = selection;
}

function handlePageChange() {
  void loadHistory();
  tableRef.value?.setScrollTop(0);
}

function reloadFromFirstPage() {
  pagination.value.currentPage = 1;
  void loadHistory();
  tableRef.value?.setScrollTop(0);
}

async function openImagePreview(item: ClipboardItem) {
  await previewClipboardImage(item, "history", "剪贴板图片");
}

async function openLink(item: ClipboardItem) {
  const safeUrl = normalizeSafeHttpUrl(item.text ?? "");
  if (!safeUrl) {
    ElMessage.warning("仅支持打开有效的 http / https 链接");
    return;
  }

  try {
    const { open } = await import("@tauri-apps/plugin-shell");
    await open(safeUrl);
  } catch (err) {
    console.error("打开链接失败:", err);
    ElMessage.error("打开链接失败");
  }
}

async function handleCopyItem(item: ClipboardItem) {
  try {
    await setClipboard(item.id, "history");
    ElMessage.success("已写入剪贴板，可直接粘贴");
  } catch {
    ElMessage.error("复制失败");
  }
}

async function handleToggleFavorite(item: ClipboardItem) {
  try {
    const favorited = await toggleFavorite(item.id);
    ElMessage.success(favorited ? "已收藏" : "已取消收藏");
    await loadHistory();
  } catch {
    ElMessage.error("收藏操作失败");
  }
}

async function handleDeleteItem(item: ClipboardItem) {
  const label = item.category === "folder" ? "文件夹" : (formatLabel[item.format] ?? item.format);
  try {
    await ElMessageBox.confirm(`确定要删除这条${label}记录吗？`, "确认删除", {
      type: "warning",
      confirmButtonText: "删除",
      cancelButtonText: "取消"
    });

    await deleteHistoryItem(item.id);
    ElMessage.success("已删除");
    await loadHistory();
  } catch (err: unknown) {
    if (err !== "cancel") {
      ElMessage.error("删除失败");
    }
  }
}

async function handleBatchDelete() {
  if (selectedItems.value.length === 0) {
    ElMessage.warning("请先选择要删除的记录");
    return;
  }

  try {
    await ElMessageBox.confirm(
      `确定要删除选中的 ${selectedItems.value.length} 条记录吗？`,
      "确认批量删除",
      {
        type: "warning",
        confirmButtonText: "删除",
        cancelButtonText: "取消"
      }
    );

    const count = selectedItems.value.length;
    await deleteHistoryItems(selectedItems.value.map((item) => item.id));
    ElMessage.success(`已删除 ${count} 条记录`);
    selectedItems.value = [];
    await loadHistory();
  } catch (err: unknown) {
    if (err !== "cancel") {
      ElMessage.error("批量删除失败");
    }
  }
}

async function handleDeleteByCategory(category: string) {
  const label = categoryLabel[category as ClipboardItem["category"]] || category;

  try {
    await ElMessageBox.confirm(
      `确定要删除所有${label}类型的记录吗？此操作不可恢复！`,
      "确认删除",
      {
        type: "warning",
        confirmButtonText: "删除",
        cancelButtonText: "取消"
      }
    );

    const count = await deleteHistoryByCategory(category);
    ElMessage.success(`已删除 ${count} 条${label}记录`);
    await loadHistory();
  } catch (err: unknown) {
    if (err !== "cancel") {
      ElMessage.error("删除失败");
    }
  }
}

async function handleClearAll() {
  try {
    await ElMessageBox.confirm(
      "确定要清空所有历史记录吗？此操作不可恢复（收藏夹不受影响）！",
      "确认清空",
      {
        type: "error",
        confirmButtonText: "清空",
        cancelButtonText: "取消"
      }
    );

    await clearHistory();
    ElMessage.success("已清空所有历史记录");
    await loadHistory();
  } catch (err: unknown) {
    if (err !== "cancel") {
      ElMessage.error("清空失败");
    }
  }
}

onMounted(async () => {
  await loadHistory();
  try {
    unlistenHandle.value = await subscribeClipboardUpdates(() => {
      void loadHistory();
    });
  } catch (err) {
    console.error("clipboard://updated listener failed for HistoryManager", err);
  }
});

onBeforeUnmount(() => {
  if (debounceHandle.value != null) {
    window.clearTimeout(debounceHandle.value);
    debounceHandle.value = null;
  }
  unlistenHandle.value?.();
});
</script>

<template>
  <div class="history-manager">
    <!-- 筛选区域 -->
    <el-card class="filter-section" shadow="never">
      <div class="filter-container">
        <el-space wrap class="filter-space">
          <el-select
            v-model="filters.dateRange"
            placeholder="时间范围"
            style="width: 130px"
            @change="reloadFromFirstPage"
          >
            <el-option label="全部" value="all" />
            <el-option label="今天" value="today" />
            <el-option label="昨天" value="yesterday" />
            <el-option label="前天" value="beforeYesterday" />
            <el-option label="自定义范围" value="customRange" />
          </el-select>

          <el-date-picker
            v-if="filters.dateRange === 'customRange'"
            v-model="filters.customDateRange"
            type="daterange"
            :clearable="false"
            range-separator="至"
            start-placeholder="开始日期"
            end-placeholder="结束日期"
            style="width: 260px"
            @change="reloadFromFirstPage"
          />

          <el-select
            v-model="filters.categories"
            multiple
            placeholder="分类筛选"
            style="width: 160px"
            collapse-tags
            collapse-tags-tooltip
            @change="reloadFromFirstPage"
          >
            <el-option label="链接" value="link" />
            <el-option label="文本" value="text" />
            <el-option label="图片" value="image" />
            <el-option label="文件" value="file" />
            <el-option label="文件夹" value="folder" />
          </el-select>

          <el-input
            v-model="filters.keyword"
            placeholder="搜索内容..."
            clearable
            :prefix-icon="Search"
            style="width: 200px"
            @input="debounceLoad"
          />
        </el-space>

        <div class="batch-operations">
          <el-space wrap>
            <el-button
              type="danger"
              size="small"
              :disabled="selectedItems.length === 0"
              @click="handleBatchDelete"
            >
              批量删除 ({{ selectedItems.length }})
            </el-button>

            <el-dropdown @command="handleDeleteByCategory">
              <el-button type="warning" size="small">
                按类型删除
                <el-icon class="el-icon--right"><ArrowDown /></el-icon>
              </el-button>
              <template #dropdown>
                <el-dropdown-menu>
                  <el-dropdown-item command="link">删除所有链接</el-dropdown-item>
                  <el-dropdown-item command="text">删除所有文本</el-dropdown-item>
                  <el-dropdown-item command="image">删除所有图片</el-dropdown-item>
                  <el-dropdown-item command="file">删除所有文件</el-dropdown-item>
                  <el-dropdown-item command="folder">删除所有文件夹</el-dropdown-item>
                </el-dropdown-menu>
              </template>
            </el-dropdown>

            <el-button type="danger" plain size="small" @click="handleClearAll">清空全部</el-button>
          </el-space>
        </div>
      </div>
    </el-card>

    <!-- 统计信息：区分当前筛选命中数与全库分类分布 -->
    <div class="stats-bar">
      <span class="stats-total">当前筛选 {{ pagination.total }} 条</span>
      <span v-if="categoryStats.length > 0" class="stats-divider">· 全库分布：</span>
      <el-tag
        v-for="stat in categoryStats"
        :key="stat[0]"
        size="small"
        :type="stat[0] === 'link' ? 'success' : 'info'"
      >
        {{ categoryLabel[stat[0] as ClipboardItem['category']] || stat[0] }}: {{ stat[1] }}
      </el-tag>
    </div>

    <!-- 记录列表：height="100%" 启用表格内部纵向滚动与吸顶表头 -->
    <div class="table-container">
      <el-table
        ref="tableRef"
        v-loading="loading"
        :data="items"
        height="100%"
        stripe
        style="width: 100%"
        empty-text="暂无记录"
        @selection-change="handleSelectionChange"
      >
        <el-table-column type="selection" width="50" />

        <el-table-column label="时间" width="118">
          <template #default="{ row }">
            {{ formatDateTime(row.createdAt) }}
          </template>
        </el-table-column>

        <el-table-column label="类型" width="90">
          <template #default="{ row }">
            <el-tag size="small" :type="row.category === 'link' ? 'success' : 'primary'">
              {{ row.category === 'link' ? '链接' : row.category === 'folder' ? '文件夹' : formatLabel[row.format as ClipboardItem['format']] || row.format }}
            </el-tag>
          </template>
        </el-table-column>

        <el-table-column label="来源" width="104">
          <template #default="{ row }">
            <el-tag v-if="row.sourceDevice" size="small" type="info" effect="plain">
              {{ row.sourceDevice }}
            </el-tag>
            <span v-else class="source-local">本机</span>
          </template>
        </el-table-column>

        <el-table-column label="内容预览" min-width="320">
          <template #default="{ row }">
            <div v-if="row.format === 'image'" class="preview-image" @click="openImagePreview(row)">
              <LazyClipboardImage :item-id="row.id" class="thumbnail" alt="预览" />
              <span class="image-label">[图片] 点击放大</span>
            </div>
            <div v-else-if="row.category === 'link'" class="preview-link" @click="openLink(row)">
              <span class="link-icon">🔗</span>
              <span class="link-text">{{ shortPreview(row, 100) }}</span>
            </div>
            <div v-else-if="row.format === 'color'" class="preview-color">
              <div
                class="color-block"
                :style="{ backgroundColor: safeCssColor(row.color || row.text) || '#ffffff' }"
              />
              <span>{{ row.color || row.text }}</span>
            </div>
            <div v-else class="preview-text">
              {{ shortPreview(row, 100) }}
            </div>
          </template>
        </el-table-column>

        <el-table-column label="操作" width="172" fixed="right">
          <template #default="{ row }">
            <el-button type="primary" size="small" link @click="handleCopyItem(row)">
              复制
            </el-button>
            <el-button type="primary" size="small" link @click="handleToggleFavorite(row)">
              {{ row.favorited ? "取消收藏" : "收藏" }}
            </el-button>
            <el-button type="danger" size="small" link @click="handleDeleteItem(row)">
              删除
            </el-button>
          </template>
        </el-table-column>
      </el-table>
    </div>

    <!-- 分页 -->
    <el-config-provider :locale="zhCn">
      <el-pagination
        v-model:current-page="pagination.currentPage"
        v-model:page-size="pagination.pageSize"
        :page-sizes="[10, 20, 50, 100]"
        :total="pagination.total"
        layout="total, sizes, prev, pager, next, jumper"
        class="pagination"
        @size-change="reloadFromFirstPage"
        @current-change="handlePageChange"
      />
    </el-config-provider>
  </div>
</template>

<style scoped>
.history-manager {
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  height: 100%;
  overflow: hidden;
}

.filter-section {
  margin-bottom: 2px;
  flex-shrink: 0;
}

.filter-container {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 16px;
  flex-wrap: wrap;
}

.filter-space {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  align-items: center;
  flex: 1;
}

.batch-operations {
  flex-shrink: 0;
}

.stats-bar {
  display: flex;
  gap: 8px;
  align-items: center;
  padding: 4px 2px;
  font-size: 13px;
  color: var(--el-text-color-regular);
  flex-wrap: wrap;
  flex-shrink: 0;
}

.stats-divider {
  color: var(--muted);
  font-size: 12px;
}

.table-container {
  flex: 1;
  min-height: 0;
  overflow: hidden;
}

.stats-total {
  font-weight: 500;
  color: var(--el-text-color-primary);
}

.preview-image {
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  transition: opacity 0.2s;
}

.preview-image:hover {
  opacity: 0.8;
}

.source-local {
  color: var(--el-text-color-placeholder);
  font-size: 12px;
}

.preview-link {
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  color: var(--el-color-success);
  transition: all 0.2s;
}

.preview-link:hover {
  opacity: 0.8;
  text-decoration: underline;
}

.link-icon {
  font-size: 16px;
  flex-shrink: 0;
}

.link-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 100%;
}

.thumbnail {
  width: 56px;
  height: 56px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--el-border-color);
  flex-shrink: 0;
}

.image-label {
  color: var(--el-text-color-regular);
  font-size: 12px;
}

.preview-color {
  display: flex;
  align-items: center;
  gap: 8px;
}

.color-block {
  width: 22px;
  height: 22px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--el-border-color);
  flex-shrink: 0;
}

.preview-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 100%;
  line-height: 1.5;
}

.pagination {
  justify-content: flex-end;
  margin-top: 8px;
  flex-shrink: 0;
}

:deep(.el-table) {
  --el-table-border-color: var(--el-border-color-lighter);
}

:deep(.el-table__row) {
  cursor: default;
}

:deep(.el-card__body) {
  padding: 12px;
}
</style>
