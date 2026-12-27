<script setup lang="ts">
import { ref, computed, onMounted, onBeforeUnmount, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { Calendar, DocumentCopy, Moon, Setting, Star, StarFilled, Sunny } from "@element-plus/icons-vue";
import { listen } from "@tauri-apps/api/event";
import type { ClipboardItem, DateRangeType } from "@/types";
import {
  fetchHistoryByDate,
  setClipboard,
  getHotkey,
  setHotkey,
  getCaptureHotkey,
  setCaptureHotkey,
  hasScreenRecordingPermission,
  requestScreenRecordingPermission,
  openScreenRecordingSettings,
  isAutostartEnabled,
  setAutostart,
  isDockVisible,
  setDockVisible,
  hasAccessibilityPermission,
  repairAccessibilityPermission,
  clearHistory,
  toggleFavorite,
  subscribeClipboardUpdates
} from "@/services/api";
import { setThemeMode } from "@/services/theme";
import {
  checkForUpdate,
  initAutoUpdate,
  installUpdate,
  showUpdateDialog,
  updateState
} from "@/services/update";
import { defaultHotkey, defaultCaptureHotkey } from "@/services/platform";
import {
  formatClock,
  getSingleDateRange,
  itemTypeLabel,
  previewClipboardImage,
  safeCssColor,
  shortPreview
} from "@/utils/clipboardFormat";
import HighlightedText from "@/components/HighlightedText.vue";
import HistoryManager from "@/components/HistoryManager.vue";
import FavoritesView from "@/components/FavoritesView.vue";
import LazyClipboardImage from "@/components/LazyClipboardImage.vue";
import ImageViewer from "@/components/ImageViewer.vue";
import SettingsShell from "@/components/SettingsShell.vue";
import AmbientLayer from "@/components/AmbientLayer.vue";
import UpdateDialog from "@/components/UpdateDialog.vue";
import { startSync, stopSync } from "@/services/sync";

const query = ref("");
const items = ref<ClipboardItem[]>([]);
const loading = ref(false);
const selectedId = ref<number | null>(null);
const activeDate = ref<DateRangeType>("today");
const customDate = ref<Date>(new Date());
const currentHotkey = ref(defaultHotkey);
const currentCaptureHotkey = ref(defaultCaptureHotkey);
const autostart = ref(false);
const dockVisible = ref(false);
const accessibilityGranted = ref(true);
const screenRecordingGranted = ref(true);
const accessibilityRepairing = ref(false);
const activeTab = ref("clipboard");

const mainTabs: Array<{ id: string; label: string; icon: unknown }> = [
  { id: "clipboard", label: "剪贴板", icon: DocumentCopy },
  { id: "favorites", label: "收藏", icon: Star },
  { id: "history", label: "历史管理", icon: Calendar },
  { id: "settings", label: "设置", icon: Setting }
];

const activeTabLabel = computed(
  () => mainTabs.find((tab) => tab.id === activeTab.value)?.label ?? ""
);

const resolvedDark = ref(document.documentElement.dataset.theme === "dark");
let themeObserver: MutationObserver | null = null;

function toggleTheme() {
  void setThemeMode(resolvedDark.value ? "light" : "dark");
}

const selectedItem = computed(() => {
  if (selectedId.value != null) {
    return items.value.find((item) => item.id === selectedId.value) ?? null;
  }
  return items.value[0] ?? null;
});

const debounceHandle = ref<number | null>(null);
const unlistenHandle = ref<(() => void) | null>(null);
const unlistenHotkeyWarning = ref<(() => void) | null>(null);
let loadRequestId = 0;

async function loadHistory() {
  const requestId = ++loadRequestId;
  loading.value = true;
  try {
    const range = getSingleDateRange(activeDate.value, customDate.value);
    const data = await fetchHistoryByDate(range.startTs, range.endTs, query.value);
    if (requestId !== loadRequestId) return;
    items.value = data;
    if (data.length === 0) {
      selectedId.value = null;
      return;
    }
    const exists = selectedId.value != null && data.some((item) => item.id === selectedId.value);
    if (!exists) {
      selectedId.value = data[0].id;
    }
  } catch (err) {
    if (requestId !== loadRequestId) return;
    console.error("加载历史失败", err);
    ElMessage.error("加载历史失败，请稍后重试。");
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
    void loadHistory();
  }, 300);
}

function selectItem(item: ClipboardItem) {
  selectedId.value = item.id;
}

async function handleItemClick(item: ClipboardItem) {
  selectItem(item);
  try {
    await setClipboard(item.id);
    ElMessage.success("已写入剪贴板，可直接粘贴。");
  } catch {
    ElMessage.error("写入剪贴板失败。");
  }
}

function handleListKeydown(event: KeyboardEvent) {
  if (items.value.length === 0) return;
  const idx = items.value.findIndex((item) => item.id === selectedItem.value?.id);
  if (event.key === "ArrowDown") {
    event.preventDefault();
    const next = Math.min(items.value.length - 1, idx < 0 ? 0 : idx + 1);
    selectedId.value = items.value[next].id;
  } else if (event.key === "ArrowUp") {
    event.preventDefault();
    const prev = Math.max(0, idx < 0 ? 0 : idx - 1);
    selectedId.value = items.value[prev].id;
  } else if (event.key === "Enter" && selectedItem.value) {
    event.preventDefault();
    void handleItemClick(selectedItem.value);
  }
}

async function handleToggleFavorite(item: ClipboardItem) {
  try {
    const favorited = await toggleFavorite(item.id);
    item.favorited = favorited;
    ElMessage.success(favorited ? "已收藏" : "已取消收藏");
  } catch {
    ElMessage.error("收藏操作失败。");
  }
}

function handleDateChange() {
  void loadHistory();
}

async function handleImageClick(item: ClipboardItem) {
  await previewClipboardImage(item, "history", "剪贴板图片");
}

async function selectTab(id: string) {
  activeTab.value = id;

  if (id === "clipboard") {
    stopAccessibilityPolling();
    void loadHistory();
    return;
  }

  if (id !== "settings") {
    stopAccessibilityPolling();
    return;
  }

  const results = await Promise.allSettled([
    getHotkey(),
    getCaptureHotkey(),
    isAutostartEnabled(),
    isDockVisible(),
    hasAccessibilityPermission(),
    hasScreenRecordingPermission()
  ]);
  if (activeTab.value !== "settings") return;

  if (results[0].status === "fulfilled") currentHotkey.value = results[0].value;
  if (results[1].status === "fulfilled") currentCaptureHotkey.value = results[1].value;
  if (results[2].status === "fulfilled") autostart.value = results[2].value;
  if (results[3].status === "fulfilled") dockVisible.value = results[3].value;
  if (results[4].status === "fulfilled") accessibilityGranted.value = results[4].value;
  if (results[5].status === "fulfilled") screenRecordingGranted.value = results[5].value;

  if (!accessibilityGranted.value) {
    startAccessibilityPolling();
  } else {
    stopAccessibilityPolling();
  }
}

async function handleAutostartChange(value: boolean) {
  autostart.value = value;
  try {
    await setAutostart(value);
    ElMessage.success(value ? "已开启开机启动" : "已关闭开机启动");
  } catch {
    autostart.value = !value;
    ElMessage.error("设置开机启动失败");
  }
}

async function handleDockVisibleChange(value: boolean) {
  dockVisible.value = value;
  try {
    await setDockVisible(value);
    ElMessage.success(value ? "已显示 Dock 图标" : "已隐藏 Dock 图标，可从菜单栏图标进入");
  } catch {
    dockVisible.value = !value;
    ElMessage.error("设置 Dock 图标失败");
  }
}

async function handleRepairAccessibility() {
  if (accessibilityRepairing.value) return;
  accessibilityRepairing.value = true;
  try {
    const result = await repairAccessibilityPermission();
    accessibilityGranted.value = result.trusted;
    if (result.trusted) {
      ElMessage.success(result.message || "已获得辅助功能权限");
      stopAccessibilityPolling();
    } else {
      ElMessage.warning(result.message || "请在系统设置里打开 Xpaste 的开关");
      startAccessibilityPolling();
    }
  } catch (error) {
    ElMessage.error(typeof error === "string" ? error : "修复辅助功能授权失败");
  } finally {
    accessibilityRepairing.value = false;
  }
}

let accessibilityTimer: number | null = null;

function stopAccessibilityPolling() {
  if (accessibilityTimer !== null) {
    window.clearInterval(accessibilityTimer);
    accessibilityTimer = null;
  }
}

function startAccessibilityPolling() {
  if (accessibilityTimer !== null) return;
  accessibilityTimer = window.setInterval(async () => {
    if (activeTab.value !== "settings" || accessibilityGranted.value) {
      stopAccessibilityPolling();
      return;
    }
    if (await hasAccessibilityPermission()) {
      accessibilityGranted.value = true;
      stopAccessibilityPolling();
      ElMessage.success("已获得辅助功能权限，选中条目后即可自动粘贴");
    }
  }, 1500);
}

async function handleRefreshAccessibility() {
  accessibilityGranted.value = await hasAccessibilityPermission();
  if (accessibilityGranted.value) {
    stopAccessibilityPolling();
    ElMessage.success("辅助功能权限正常");
  } else {
    ElMessage.warning("仍未获得辅助功能权限，请点「一键修复」清除失效记录后重新授权");
  }
}

async function handleHotkeyApply(value: string) {
  const next = value.trim();
  if (!next || next === currentHotkey.value) return;
  try {
    await setHotkey(next);
    currentHotkey.value = await getHotkey();
    ElMessage.success(`快捷键已更新为 ${currentHotkey.value}`);
  } catch (err) {
    const previous = currentHotkey.value;
    currentHotkey.value = "";
    currentHotkey.value = previous;
    ElMessage.error(typeof err === "string" ? err : "设置快捷键失败");
  }
}

async function handleCaptureHotkeyApply(value: string) {
  const next = value.trim();
  if (!next || next === currentCaptureHotkey.value) return;
  try {
    await setCaptureHotkey(next);
    currentCaptureHotkey.value = await getCaptureHotkey();
    ElMessage.success(`截图快捷键已更新为 ${currentCaptureHotkey.value}`);
  } catch (err) {
    const previous = currentCaptureHotkey.value;
    currentCaptureHotkey.value = "";
    currentCaptureHotkey.value = previous;
    ElMessage.error(typeof err === "string" ? err : "设置截图快捷键失败");
  }
}

async function handleRequestScreenRecording() {
  try {
    const granted = await requestScreenRecordingPermission();
    screenRecordingGranted.value = granted;
    if (granted) {
      ElMessage.success("已获得屏幕录制权限");
      return;
    }
    await openScreenRecordingSettings();
    ElMessage.info("请在系统设置里打开 Xpaste 的开关，然后完全退出并重新打开 Xpaste");
  } catch {
    ElMessage.error("打开屏幕录制设置失败");
  }
}

async function handleRefreshScreenRecording() {
  screenRecordingGranted.value = await hasScreenRecordingPermission();
  if (screenRecordingGranted.value) {
    ElMessage.success("屏幕录制权限正常");
  } else {
    ElMessage.warning("仍未获得屏幕录制权限，授权后需要重启 Xpaste 才会生效");
  }
}

async function clearDataInSettings() {
  try {
    await ElMessageBox.confirm(
      "确定要清空所有剪贴板历史记录吗？此操作不可恢复（收藏夹记录不会被清空）。",
      "确认清理存储",
      {
        type: "error",
        confirmButtonText: "确认清空",
        cancelButtonText: "取消"
      }
    );
  } catch {
    return;
  }

  try {
    await clearHistory();
    ElMessage.success("历史记录已清空");
    await loadHistory();
  } catch {
    ElMessage.error("清空数据失败");
  }
}

/* ===== 自动更新 ===== */

const updateChecking = ref(false);

const updateStatusText = computed(() => {
  switch (updateState.phase) {
    case "checking":
      return "正在检查…";
    case "available":
    case "downloading":
      return `发现新版本 v${updateState.version}，正在下载 ${updateState.percent}%`;
    case "ready":
      return `新版本 v${updateState.version} 已下载完成`;
    case "installing":
      return "正在启动安装程序…";
    case "latest":
      return `已是最新版本${updateState.currentVersion ? `（v${updateState.currentVersion}）` : ""}`;
    case "error":
      return updateState.error || "检查更新失败";
    default:
      return "每次启动会自动检查一次更新";
  }
});

async function handleCheckUpdate() {
  if (updateChecking.value) return;
  updateChecking.value = true;
  try {
    const hasUpdate = await checkForUpdate(false);
    if (hasUpdate) {
      showUpdateDialog();
    } else if (updateState.phase === "latest") {
      ElMessage.success("当前已是最新版本");
    } else if (updateState.phase === "error") {
      ElMessage.warning(updateState.error || "检查更新失败");
    }
  } finally {
    updateChecking.value = false;
  }
}

async function handleUpdateAction() {
  if (updateState.phase === "ready") {
    await installUpdate();
    return;
  }
  await handleCheckUpdate();
}

onMounted(async () => {
  await loadHistory();
  void initAutoUpdate();
  startSync();

  themeObserver = new MutationObserver(() => {
    resolvedDark.value = document.documentElement.dataset.theme === "dark";
  });
  themeObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme"]
  });

  currentHotkey.value = await getHotkey();
  currentCaptureHotkey.value = await getCaptureHotkey();
  autostart.value = await isAutostartEnabled();

  try {
    unlistenHandle.value = await subscribeClipboardUpdates(() => {
      void loadHistory();
    });
  } catch (err) {
    console.error("clipboard://updated listener failed", err);
  }

  try {
    unlistenHotkeyWarning.value = await listen<string>("hotkey://warning", (event) => {
      if (event.payload) {
        ElMessage.warning({ message: event.payload, duration: 6000 });
      }
    });
  } catch {
    // 非 Tauri 环境静默忽略
  }
});

onBeforeUnmount(() => {
  themeObserver?.disconnect();
  stopAccessibilityPolling();
  stopSync();
  if (debounceHandle.value != null) {
    window.clearTimeout(debounceHandle.value);
    debounceHandle.value = null;
  }
  unlistenHandle.value?.();
  unlistenHotkeyWarning.value?.();
});

watch(query, scheduleLoad);
watch(customDate, () => {
  if (activeDate.value === "custom") {
    void loadHistory();
  }
});
</script>

<template>
  <div class="app-shell">
    <AmbientLayer />
    <UpdateDialog />
    <ImageViewer />

    <!-- 左侧固定侧边栏 -->
    <aside class="sidebar">
      <div class="sidebar-brand" data-tauri-drag-region>
        <span class="brand-logo" aria-hidden="true">X</span>
        <span class="brand-name">Xpaste</span>
      </div>

      <nav class="sidebar-nav" aria-label="主导航">
        <button
          v-for="tab in mainTabs"
          :key="tab.id"
          type="button"
          class="sidebar-item"
          :class="{ 'is-active': activeTab === tab.id }"
          :title="tab.label"
          @click="selectTab(tab.id)"
        >
          <el-icon :size="16"><component :is="tab.icon" /></el-icon>
          <span class="sidebar-item-label">{{ tab.label }}</span>
        </button>
      </nav>
    </aside>

    <!-- 右侧主列：标题栏 + 内容区 -->
    <div class="main-column">
      <header class="main-header" data-tauri-drag-region>
        <h1 class="page-title">{{ activeTabLabel }}</h1>
        <div class="header-drag" data-tauri-drag-region></div>
        <div class="header-actions">
          <button
            type="button"
            class="toolbar-icon-btn"
            :title="resolvedDark ? '切换到浅色模式' : '切换到深色模式'"
            @click="toggleTheme"
          >
            <el-icon :size="16">
              <Sunny v-if="resolvedDark" />
              <Moon v-else />
            </el-icon>
          </button>
        </div>
      </header>

      <main class="main-content">
        <!-- 剪贴板页面 -->
        <div v-if="activeTab === 'clipboard'" class="content">
          <section class="panel">
            <div class="panel-header">
              <span>历史记录</span>
              <div class="panel-toolbar">
                <el-input
                  v-model="query"
                  placeholder="搜索剪贴板历史..."
                  clearable
                  style="max-width: 240px"
                />
                <span class="item-count">{{ items.length }} 条</span>
              </div>
            </div>
            <div class="date-tabs">
              <el-tabs v-model="activeDate" @tab-change="handleDateChange">
                <el-tab-pane label="今天" name="today" />
                <el-tab-pane label="昨天" name="yesterday" />
                <el-tab-pane label="前天" name="beforeYesterday" />
                <el-tab-pane label="自定义" name="custom">
                  <el-date-picker
                    v-model="customDate"
                    type="date"
                    :clearable="false"
                    placeholder="选择日期"
                    style="width: 100%; margin-top: 8px"
                  />
                </el-tab-pane>
              </el-tabs>
            </div>
            <div
              class="panel-body"
              tabindex="0"
              v-loading="loading && items.length === 0"
              @keydown="handleListKeydown"
            >
              <div
                v-for="item in items"
                :key="item.id"
                class="history-item"
                :class="{ active: item.id === selectedItem?.id }"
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
                      class="fav-star-btn"
                      :class="{ 'is-favorited': item.favorited }"
                      :title="item.favorited ? '取消收藏' : '收藏'"
                      @click.stop="handleToggleFavorite(item)"
                    >
                      <el-icon :size="14">
                        <StarFilled v-if="item.favorited" />
                        <Star v-else />
                      </el-icon>
                    </button>
                    <span
                      v-if="item.sourceDevice"
                      class="source-device"
                      :title="`这一条来自 ${item.sourceDevice}`"
                    >{{ item.sourceDevice }}</span>
                    <span>{{ formatClock(item.createdAt) }}</span>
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
                  <LazyClipboardImage :item-id="item.id" class="thumbnail" alt="预览" />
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
              <el-empty v-if="!loading && items.length === 0" description="暂无记录" />
            </div>
          </section>
        </div>

        <!-- 收藏页面 -->
        <FavoritesView v-else-if="activeTab === 'favorites'" />

        <!-- 历史管理页面 -->
        <div v-else-if="activeTab === 'history'" class="history-manager-container">
          <HistoryManager />
        </div>

        <!-- 设置页 -->
        <div v-else-if="activeTab === 'settings'" class="settings-page">
          <SettingsShell
            :active="activeTab === 'settings'"
            :current-hotkey="currentHotkey"
            :current-capture-hotkey="currentCaptureHotkey"
            :autostart="autostart"
            :dock-visible="dockVisible"
            :accessibility-granted="accessibilityGranted"
            :accessibility-repairing="accessibilityRepairing"
            :screen-recording-granted="screenRecordingGranted"
            :update-checking="updateChecking"
            :update-status-text="updateStatusText"
            :update-action-text="updateState.phase === 'ready' ? '重启并安装' : '检查更新'"
            @update:current-hotkey="handleHotkeyApply"
            @update:current-capture-hotkey="handleCaptureHotkeyApply"
            @update:autostart="handleAutostartChange"
            @update:dock-visible="handleDockVisibleChange"
            @repair-accessibility="handleRepairAccessibility"
            @refresh-accessibility="handleRefreshAccessibility"
            @request-screen-recording="handleRequestScreenRecording"
            @refresh-screen-recording="handleRefreshScreenRecording"
            @clear-data="clearDataInSettings"
            @update-action="handleUpdateAction"
          />
        </div>
      </main>
    </div>
  </div>
</template>

<style scoped>
.panel-toolbar {
  display: flex;
  gap: 12px;
  align-items: center;
}

.item-count {
  font-size: 12px;
  color: var(--muted);
  white-space: nowrap;
}

.source-device {
  max-width: 92px;
  padding: 1px 6px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  background: var(--hover-bg);
  border-radius: var(--radius-pill);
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
