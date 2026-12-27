<script setup lang="ts">
import { ref, watch } from "vue";
import { Brush, Connection, Tools } from "@element-plus/icons-vue";
import ThemeSettings from "@/components/ThemeSettings.vue";
import SyncSettings from "@/components/SyncSettings.vue";
import {
  captureHotkeyPlaceholder,
  defaultCaptureHotkey,
  defaultHotkey,
  hotkeyPlaceholder,
  isMacOS,
  modifierHint
} from "@/services/platform";

const props = defineProps<{
  active: boolean;
  currentHotkey: string;
  currentCaptureHotkey: string;
  autostart: boolean;
  dockVisible: boolean;
  accessibilityGranted: boolean;
  accessibilityRepairing: boolean;
  screenRecordingGranted: boolean;
  updateChecking: boolean;
  updateStatusText: string;
  updateActionText: string;
}>();

const emit = defineEmits<{
  (event: "update:currentHotkey", value: string): void;
  (event: "update:currentCaptureHotkey", value: string): void;
  (event: "update:autostart", value: boolean): void;
  (event: "update:dockVisible", value: boolean): void;
  (event: "repair-accessibility"): void;
  (event: "refresh-accessibility"): void;
  (event: "request-screen-recording"): void;
  (event: "refresh-screen-recording"): void;
  (event: "clear-data"): void;
  (event: "update-action"): void;
}>();

type NavId = "appearance" | "sync" | "general";

const navItems: Array<{ id: NavId; label: string; icon: unknown }> = [
  { id: "appearance", label: "外观", icon: Brush },
  { id: "sync", label: "同步", icon: Connection },
  { id: "general", label: "通用", icon: Tools }
];

const activeNav = ref<NavId>("appearance");
const hotkeyDraft = ref(props.currentHotkey);
const captureHotkeyDraft = ref(props.currentCaptureHotkey);
const recordingSlot = ref<"popup" | "capture" | null>(null);

function syncDraft() {
  hotkeyDraft.value = props.currentHotkey;
  captureHotkeyDraft.value = props.currentCaptureHotkey;
}

watch(
  () => [props.active, props.currentHotkey, props.currentCaptureHotkey] as const,
  () => {
    syncDraft();
  },
  { immediate: true }
);

function selectNav(id: NavId) {
  activeNav.value = id;
}

/** 把按键事件格式化为后端 HotkeySpec 接受的组合键（如 Ctrl+Shift+V / Cmd+Shift+A）。 */
function formatRecordedHotkey(event: KeyboardEvent): string | null {
  const mods: string[] = [];
  if (event.ctrlKey) mods.push("Ctrl");
  if (event.altKey) mods.push(isMacOS ? "Option" : "Alt");
  if (event.shiftKey) mods.push("Shift");
  if (event.metaKey) mods.push(isMacOS ? "Cmd" : "Win");
  if (mods.length === 0) return null;

  // 使用 event.code（如 KeyV）避免 Option/Alt 组合在 macOS 下把字母变成特殊符号（如 √）
  const codeMatch = /^Key([A-Z])$/.exec(event.code);
  const key = codeMatch
    ? codeMatch[1]
    : /^[a-zA-Z]$/.test(event.key)
      ? event.key.toUpperCase()
      : null;
  if (!key) return null;
  return [...mods, key].join("+");
}

function handleRecorderKeydown(slot: "popup" | "capture", event: KeyboardEvent) {
  if (event.key === "Escape") {
    event.preventDefault();
    recordingSlot.value = null;
    syncDraft();
    return;
  }
  if (event.key === "Tab") {
    recordingSlot.value = null;
    return;
  }
  event.preventDefault();
  event.stopPropagation();

  const combo = formatRecordedHotkey(event);
  if (!combo) return;

  recordingSlot.value = null;
  if (slot === "popup") {
    hotkeyDraft.value = combo;
    emit("update:currentHotkey", combo);
  } else {
    captureHotkeyDraft.value = combo;
    emit("update:currentCaptureHotkey", combo);
  }
}

function resetDefaultHotkey(slot: "popup" | "capture") {
  recordingSlot.value = null;
  if (slot === "popup") {
    hotkeyDraft.value = defaultHotkey;
    emit("update:currentHotkey", defaultHotkey);
  } else {
    captureHotkeyDraft.value = defaultCaptureHotkey;
    emit("update:currentCaptureHotkey", defaultCaptureHotkey);
  }
}
</script>

<template>
  <div class="settings-shell">
    <nav class="settings-nav">
      <button
        v-for="item in navItems"
        :key="item.id"
        type="button"
        class="settings-nav-item"
        :class="{ 'is-active': activeNav === item.id }"
        @click="selectNav(item.id)"
      >
        <el-icon :size="15"><component :is="item.icon" /></el-icon>
        <span>{{ item.label }}</span>
      </button>
    </nav>

    <section class="settings-content">
      <ThemeSettings v-if="activeNav === 'appearance'" :active="props.active" />

      <SyncSettings v-else-if="activeNav === 'sync'" />

      <div v-else class="settings-group">
        <div class="settings-row">
          <div class="settings-row-main">
            <div class="settings-row-label">快捷面板热键</div>
            <div class="settings-row-desc">
              当前生效：{{ currentHotkey }}。点击右侧输入框直接按下组合键即可录制（需包含
              {{ modifierHint }} 与 A-Z，立即生效）。
            </div>
          </div>
          <div class="settings-row-control">
            <input
              type="text"
              readonly
              class="hotkey-recorder"
              :class="{ 'is-recording': recordingSlot === 'popup' }"
              :value="recordingSlot === 'popup' ? '请按下组合键…（Esc 取消）' : hotkeyDraft"
              :placeholder="hotkeyPlaceholder"
              @focus="recordingSlot = 'popup'"
              @blur="recordingSlot === 'popup' && (recordingSlot = null)"
              @keydown="handleRecorderKeydown('popup', $event)"
            />
            <el-button
              v-if="currentHotkey !== defaultHotkey"
              size="small"
              text
              @click="resetDefaultHotkey('popup')"
            >
              恢复默认
            </el-button>
          </div>
        </div>

        <div class="settings-row">
          <div class="settings-row-main">
            <div class="settings-row-label">截图快捷键</div>
            <div class="settings-row-desc">
              当前生效：{{ currentCaptureHotkey }}。按下后冻结屏幕，拖拽选区，回车即复制到剪贴板并进入历史。
            </div>
          </div>
          <div class="settings-row-control">
            <input
              type="text"
              readonly
              class="hotkey-recorder"
              :class="{ 'is-recording': recordingSlot === 'capture' }"
              :value="recordingSlot === 'capture' ? '请按下组合键…（Esc 取消）' : captureHotkeyDraft"
              :placeholder="captureHotkeyPlaceholder"
              @focus="recordingSlot = 'capture'"
              @blur="recordingSlot === 'capture' && (recordingSlot = null)"
              @keydown="handleRecorderKeydown('capture', $event)"
            />
            <el-button
              v-if="currentCaptureHotkey !== defaultCaptureHotkey"
              size="small"
              text
              @click="resetDefaultHotkey('capture')"
            >
              恢复默认
            </el-button>
          </div>
        </div>

        <div class="settings-row">
          <div class="settings-row-main">
            <div class="settings-row-label">开机启动</div>
            <div class="settings-row-desc">登录系统后自动在后台运行</div>
          </div>
          <div class="settings-row-control">
            <el-switch
              :model-value="autostart"
              @update:model-value="emit('update:autostart', Boolean($event))"
            />
          </div>
        </div>

        <div v-if="isMacOS" class="settings-row">
          <div class="settings-row-main">
            <div class="settings-row-label">显示 Dock 图标</div>
            <div class="settings-row-desc">
              关闭后只在菜单栏保留图标，入口仍可用：左键显示主窗口，右键出菜单
            </div>
          </div>
          <div class="settings-row-control">
            <el-switch
              :model-value="dockVisible"
              @update:model-value="emit('update:dockVisible', Boolean($event))"
            />
          </div>
        </div>

        <div v-if="isMacOS" class="settings-row">
          <div class="settings-row-main">
            <div class="settings-row-label">
              自动粘贴权限
              <el-tag
                size="small"
                :type="accessibilityGranted ? 'success' : 'warning'"
                effect="light"
                style="margin-left: 8px; vertical-align: middle"
              >
                {{ accessibilityGranted ? "已授权" : "未授权" }}
              </el-tag>
            </div>
            <div class="settings-row-desc">
              <template v-if="accessibilityGranted">
                已获得「辅助功能」权限，选中条目后会自动粘贴到当前输入框
              </template>
              <template v-else>
                未获得「辅助功能」权限，目前只能复制到剪贴板、需要手动 ⌘V。点「一键修复」会先清掉系统里那条绑着旧签名的失效记录，再用当前版本重新申请
              </template>
            </div>
          </div>
          <div class="settings-row-control">
            <el-button v-if="accessibilityGranted" plain @click="emit('refresh-accessibility')">
              重新检测
            </el-button>
            <el-button
              v-else
              type="primary"
              :loading="accessibilityRepairing"
              @click="emit('repair-accessibility')"
            >
              一键修复
            </el-button>
          </div>
        </div>

        <div v-if="isMacOS" class="settings-row">
          <div class="settings-row-main">
            <div class="settings-row-label">
              截图权限
              <el-tag
                size="small"
                :type="screenRecordingGranted ? 'success' : 'warning'"
                effect="light"
                style="margin-left: 8px; vertical-align: middle"
              >
                {{ screenRecordingGranted ? "已授权" : "未授权" }}
              </el-tag>
            </div>
            <div class="settings-row-desc">
              <template v-if="screenRecordingGranted">
                已获得「屏幕录制」权限，截图快捷键可以正常使用
              </template>
              <template v-else>
                未获得「屏幕录制」权限，按截图快捷键只会提示无法截图。授权后需要退出并重新打开 Xpaste 才会生效
              </template>
            </div>
          </div>
          <div class="settings-row-control">
            <el-button v-if="screenRecordingGranted" plain @click="emit('refresh-screen-recording')">
              重新检测
            </el-button>
            <el-button v-else type="primary" @click="emit('request-screen-recording')">
              去授权
            </el-button>
          </div>
        </div>

        <div class="settings-row">
          <div class="settings-row-main">
            <div class="settings-row-label">数据管理</div>
            <div class="settings-row-desc">清空所有剪贴板历史记录，操作不可恢复（需二次确认）</div>
          </div>
          <div class="settings-row-control">
            <el-button type="danger" plain @click="emit('clear-data')">清理存储</el-button>
          </div>
        </div>

        <div class="settings-row">
          <div class="settings-row-main">
            <div class="settings-row-label">软件更新</div>
            <div class="settings-row-desc">{{ updateStatusText }}</div>
          </div>
          <div class="settings-row-control">
            <el-button :loading="updateChecking" @click="emit('update-action')">
              {{ updateActionText }}
            </el-button>
          </div>
        </div>
      </div>
    </section>
  </div>
</template>

<style scoped>
.hotkey-recorder {
  width: 200px;
  height: 32px;
  padding: 0 10px;
  border: 1px solid var(--stroke-strong);
  border-radius: var(--radius-sm);
  background: var(--control-bg);
  color: var(--text);
  font-size: 13px;
  text-align: center;
  cursor: pointer;
  outline: none;
  transition: border-color 0.14s ease, box-shadow 0.14s ease;
}

.hotkey-recorder:hover {
  border-color: var(--border-strong-hover);
}

.hotkey-recorder.is-recording {
  border-color: var(--accent);
  box-shadow: 0 0 0 2px var(--selection-bg);
  color: var(--accent);
}
</style>
