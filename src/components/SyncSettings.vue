<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { ArrowDown, CopyDocument, Refresh, Search, Warning } from "@element-plus/icons-vue";
import { copySecretText } from "@/services/api";
import {
  addManualPeer,
  disableSync,
  enableSync,
  explainLanError,
  formatSyncCode,
  getStatus,
  isWeakLegacyCode,
  lanDiagnose,
  lanLocalAddrs,
  loadConfig,
  normalizeCode,
  removeManualPeer,
  rotateCode,
  setLanOnly,
  setSyncImages,
  setSyncMode,
  subscribeConfig,
  subscribeStatus,
  syncNow,
  type SyncConfig,
  type SyncMode,
  type SyncStatus
} from "@/services/sync";

const config = ref<SyncConfig>(loadConfig());
const status = ref<SyncStatus>(getStatus());
const joinInput = ref("");
const busy = ref(false);

const peerInput = ref("");
const peerBusy = ref(false);
const diagBusy = ref(false);
const localAddrs = ref<string[]>([]);
const diagnosisText = ref("");
const advancedOpen = ref(false);

/** 仅当输入为纯数字（及空格/连字符）时按 3+3 分组；粘贴 XP2-/XP1- 高熵同步码原样保留。 */
watch(joinInput, (value) => {
  if (!value) return;
  if (/^[0-9\s-]+$/.test(value)) {
    const digits = value.replace(/\D/g, "").slice(0, 6);
    const formatted = digits.length > 3 ? `${digits.slice(0, 3)} ${digits.slice(3)}` : digits;
    if (formatted !== value) joinInput.value = formatted;
  }
});

let unsubscribeStatus: (() => void) | null = null;
let unsubscribeConfig: (() => void) | null = null;

onMounted(() => {
  unsubscribeStatus = subscribeStatus((value) => {
    status.value = value;
  });
  unsubscribeConfig = subscribeConfig((value) => {
    config.value = value;
  });
  void lanLocalAddrs().then((list) => {
    localAddrs.value = list;
  });
});

onBeforeUnmount(() => {
  unsubscribeStatus?.();
  unsubscribeConfig?.();
});

const formattedCode = computed(() => formatSyncCode(config.value.code));
const isLegacyCode = computed(() => isWeakLegacyCode(config.value.code));
const relayMissing = computed(() => !config.value.relay);
const lanMode = computed(() => config.value.lanOnly || !config.value.relay);

const advancedDirty = computed(
  () =>
    config.value.lanOnly ||
    config.value.syncImages ||
    config.value.mode !== "both" ||
    (config.value.manualPeers?.length ?? 0) > 0
);

const modeLabel = computed(() => {
  if (config.value.mode === "send") return "仅发送";
  if (config.value.mode === "receive") return "仅接收";
  return "";
});

const peerLabel = computed(() => {
  const names = status.value.lanPeerNames;
  if (names && names.length > 0) return names.join("、");
  return `${status.value.lanPeers} 台设备`;
});

const unreachableText = computed(() => status.value.lanUnreachable?.[0] ?? "");

const skippedText = computed(() => {
  const skipped = status.value.skipped ?? 0;
  if (!skipped) return "";
  return ` · 有 ${skipped} 条解不开（两台的同步码可能不一致）`;
});

const statusText = computed(() => {
  if (!config.value.enabled) return "未启用";
  if (status.value.busy) return "同步中…";
  if (status.value.lastError) return status.value.lastError + skippedText.value;

  const prefix = modeLabel.value ? `${modeLabel.value} · ` : "";

  if (lanMode.value) {
    if (status.value.lanPeers === 0) {
      return "还没发现同房间设备：确认两台连的是同一个 Wi-Fi、同步码一致；自动发现不生效时，到「高级设置」里手动填对方 IP";
    }
    const base = `已发现 ${peerLabel.value}`;
    if (unreachableText.value) {
      return `${prefix}${base}，但连不上：${unreachableText.value}`;
    }
    if (!status.value.lastSyncAt) return `${prefix}${base} · 等待首次同步`;
    const time = new Date(status.value.lastSyncAt).toLocaleTimeString();
    return `${prefix}${base} · 上次同步 ${time} · 收到 ${status.value.lastPulled} 条 · 发出 ${status.value.lastPushed} 条${skippedText.value}`;
  }

  if (!status.value.lastSyncAt) return `${prefix}等待首次同步`;
  const time = new Date(status.value.lastSyncAt).toLocaleTimeString();
  return `${prefix}上次同步 ${time} · 收到 ${status.value.lastPulled} 条 · 发出 ${status.value.lastPushed} 条${skippedText.value}`;
});

const statusWarning = computed(
  () =>
    Boolean(status.value.lastError) ||
    Boolean(unreachableText.value) ||
    Boolean(status.value.skipped)
);

const manualPeers = computed(() => config.value.manualPeers ?? []);
const localAddrsText = computed(() =>
  localAddrs.value.length > 0 ? localAddrs.value.join("、") : "未获取到（检查网络连接）"
);

async function handleAddPeer() {
  const addr = peerInput.value.trim();
  if (!addr) {
    ElMessage.error("请填写对方的 IP，例如 192.168.1.8");
    return;
  }
  peerBusy.value = true;
  try {
    const result = await addManualPeer(addr);
    config.value = loadConfig();
    peerInput.value = "";
    if (result.ok) {
      ElMessage.success(result.message);
    } else {
      ElMessage.warning(result.message);
    }
    void syncNow();
  } catch (error) {
    ElMessage.error(error instanceof Error ? error.message : "添加失败");
  } finally {
    peerBusy.value = false;
  }
}

function handleRemovePeer(addr: string) {
  config.value = removeManualPeer(addr);
  ElMessage.success(`已移除 ${addr}`);
}

async function handleDiagnose() {
  diagBusy.value = true;
  try {
    localAddrs.value = await lanLocalAddrs();
    const result = await lanDiagnose();
    if (!result) {
      diagnosisText.value = "诊断不可用（桌面端才支持）";
      return;
    }
    if (!result.roomConfigured) {
      diagnosisText.value = "还没开启同步：先把上面的多设备同步开关打开";
      return;
    }
    if (!result.started) {
      diagnosisText.value =
        result.lastError ||
        `端口 ${result.servicePort} 没能监听，通常是另一个 Xpaste 还在运行，退出旧版本后重试`;
      return;
    }
    if (result.peers.length === 0) {
      diagnosisText.value = `端口正常（TCP ${result.servicePort} / UDP ${result.discoveryPort}），但没收到任何设备的广播：两台可能不在同一网段，或被路由器隔离。到「高级设置」里手动添加对方 IP（本机 ${localAddrsText.value}）；macOS 还要在 系统设置 → 隐私与安全性 → 本地网络 里允许 Xpaste，Windows 首次运行要允许防火墙访问`;
      return;
    }
    const failed = result.peers.filter((peer) => !peer.ok);
    if (failed.length === 0) {
      diagnosisText.value = `一切正常：和 ${result.peers.length} 台设备都能握手，端口 ${result.servicePort}`;
      return;
    }
    diagnosisText.value = failed
      .map((peer) => `${peer.device || peer.addr}：${explainLanError(peer.error)}`)
      .join("；");
  } finally {
    diagBusy.value = false;
  }
}

async function handleToggle(value: boolean) {
  try {
    if (value) {
      await enableSync();
      config.value = loadConfig();
      ElMessage.success("已开启同步，正在和另一端对齐");
    } else {
      disableSync();
      config.value = loadConfig();
    }
  } catch (error) {
    ElMessage.error(error instanceof Error ? error.message : "开启失败");
  }
}

async function handleJoin() {
  const normalized = normalizeCode(joinInput.value);
  if (!normalized) {
    ElMessage.error("同步码格式无效，支持 XP2-... 高熵码或旧版 6 位数字码");
    return;
  }
  busy.value = true;
  try {
    await enableSync(normalized);
    config.value = loadConfig();
    joinInput.value = "";
    ElMessage.success("已加入，另一端的历史会陆续同步过来");
  } catch (error) {
    ElMessage.error(error instanceof Error ? error.message : "加入失败");
  } finally {
    busy.value = false;
  }
}

async function handleCopy() {
  if (!config.value.code) return;
  try {
    await copySecretText(config.value.code);
    ElMessage.success("同步码已安全复制（不会写入剪贴板历史），切勿公开发布");
  } catch {
    try {
      await navigator.clipboard.writeText(config.value.code);
      ElMessage.success("同步码已复制，切勿发到公开的地方");
    } catch {
      ElMessage.error("复制失败，请手动选中复制");
    }
  }
}

async function handleRotate() {
  try {
    await ElMessageBox.confirm(
      "更换同步码会创建全新房间，已配对的其他设备将立刻断开，需要在各设备上重新输入新同步码。确定要换新吗？",
      "更换同步码",
      {
        type: "warning",
        confirmButtonText: "确认换新",
        cancelButtonText: "取消"
      }
    );
  } catch {
    return;
  }
  rotateCode();
  config.value = loadConfig();
  ElMessage.success("已生成新的高熵同步码，请在其他设备重新加入");
}

function handleLanToggle(value: boolean) {
  config.value = setLanOnly(value);
  ElMessage.success(
    value ? "已切换为局域网直连，同一 Wi-Fi 下的设备会互相发现" : "已恢复中继同步，局域网通道继续并行可用"
  );
}

function handleModeChange(value: SyncMode) {
  config.value = setSyncMode(value);
  ElMessage.success(
    value === "both"
      ? "已切回双向同步，期间积压的内容会一并补发和补收"
      : value === "send"
        ? "只发送：本机内容会传给对方，但不接收对方的内容"
        : "只接收：只拉取对方的内容，本机内容不会传出去"
  );
}

function handleImagesToggle(value: boolean) {
  config.value = setSyncImages(value);
  ElMessage.success(
    value ? "已开启图片同步，会补推最近 7 天的图片" : "已关闭图片同步，只同步文字"
  );
}

async function handleSyncNow() {
  busy.value = true;
  try {
    await syncNow();
    config.value = loadConfig();
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div class="settings-group">
    <div class="settings-row">
      <div class="settings-row-main">
        <div class="settings-row-label">多设备同步</div>
        <div class="settings-row-desc">
          用同一个同步码在多台设备间端到端加密共享剪贴板历史；中继与局域网传输均只见密文
        </div>
      </div>
      <div class="settings-row-control">
        <el-switch :model-value="config.enabled" @update:model-value="handleToggle(Boolean($event))" />
      </div>
    </div>

    <template v-if="config.enabled">
      <div class="settings-row">
        <div class="settings-row-main">
          <div class="settings-row-label">同步状态</div>
          <div class="settings-row-desc">
            {{ statusText }}
            <template v-if="statusWarning">
              <el-icon class="sync-warn"><Warning /></el-icon>
            </template>
          </div>
        </div>
        <div class="settings-row-control">
          <el-button :loading="busy || status.busy" @click="handleSyncNow">立即同步</el-button>
        </div>
      </div>

      <div class="settings-row">
        <div class="settings-row-main">
          <div class="settings-row-label">
            同步码
            <el-tag
              v-if="isLegacyCode"
              size="small"
              type="warning"
              effect="plain"
              class="sync-advanced-tag"
            >
              旧版 6 位短码
            </el-tag>
          </div>
          <div class="settings-row-desc">
            <template v-if="isLegacyCode">
              当前使用旧版 6 位数字码（兼容老设备），建议所有设备升级后点击「换新」升级为 128 位高熵同步码
            </template>
            <template v-else>
              同步码等同于端到端加密密钥，在另一台设备粘贴即可配对；点击「复制」不会写入剪贴板历史
            </template>
          </div>
          <div class="sync-self">本机：{{ config.deviceName }}</div>
        </div>
        <div class="settings-row-control">
          <code
            class="sync-code"
            :class="{ 'sync-code--short': isLegacyCode }"
            :title="formattedCode"
          >{{ formattedCode }}</code>
          <el-button :icon="CopyDocument" size="small" @click="handleCopy">复制</el-button>
          <el-button :icon="Refresh" size="small" @click="handleRotate">换新</el-button>
        </div>
      </div>
    </template>

    <div v-if="relayMissing && !config.lanOnly" class="settings-row">
      <div class="settings-row-main">
        <div class="settings-row-label">当前仅启用局域网直连</div>
        <div class="settings-row-desc">
          当前安装包未内置公网中继地址，已自动走局域网直连模式；同 Wi-Fi 设备可直接互通
        </div>
      </div>
    </div>

    <div class="settings-row">
      <div class="settings-row-main">
        <div class="settings-row-label">在另一台设备加入</div>
        <div class="settings-row-desc">
          粘贴另一台设备的同步码（支持新版 XP2 高熵码及旧版 6 位数字码），加入同一个加密房间
        </div>
      </div>
      <div class="settings-row-control">
        <el-input
          v-model="joinInput"
          placeholder="粘贴 XP2-... 或 6 位数字码"
          style="width: 220px"
          @keyup.enter="handleJoin"
        />
        <el-button type="primary" :loading="busy" @click="handleJoin">加入</el-button>
      </div>
    </div>

    <div
      v-if="config.enabled"
      class="settings-row sync-advanced-row"
      @click="advancedOpen = !advancedOpen"
    >
      <div class="settings-row-main">
        <div class="settings-row-label">
          高级设置
          <el-tag
            v-if="advancedDirty"
            size="small"
            type="warning"
            effect="plain"
            class="sync-advanced-tag"
          >
            已自定义
          </el-tag>
        </div>
        <div class="settings-row-desc">局域网直连、手动添加设备、网络诊断、同步方向与图片同步</div>
      </div>
      <div class="settings-row-control">
        <el-button size="small" text>
          {{ advancedOpen ? "收起" : "展开" }}
          <el-icon class="sync-advanced-arrow" :class="{ 'is-open': advancedOpen }">
            <ArrowDown />
          </el-icon>
        </el-button>
      </div>
    </div>

    <template v-if="config.enabled && advancedOpen">
      <div class="settings-row">
        <div class="settings-row-main">
          <div class="settings-row-label">局域网直连</div>
          <div class="settings-row-desc">
            同一 Wi-Fi 下直接互联，不经过公网中继；关闭时中继与局域网并行，哪条通都能同步
          </div>
        </div>
        <div class="settings-row-control">
          <el-switch
            :model-value="config.lanOnly"
            @update:model-value="handleLanToggle(Boolean($event))"
          />
        </div>
      </div>

      <div class="settings-row">
        <div class="settings-row-main">
          <div class="settings-row-label">手动添加设备</div>
          <div class="settings-row-desc">
            自动发现收不到时，填对方 IP 走纯 TCP 直连；两台互填最稳
            <div class="sync-self">本机地址：{{ localAddrsText }}</div>
            <div v-if="manualPeers.length" class="sync-peers">
              <el-tag
                v-for="peer in manualPeers"
                :key="peer"
                size="small"
                closable
                @close="handleRemovePeer(peer)"
                >{{ peer }}</el-tag
              >
            </div>
          </div>
        </div>
        <div class="settings-row-control">
          <el-input
            v-model="peerInput"
            placeholder="192.168.1.8"
            style="width: 160px"
            @keyup.enter="handleAddPeer"
          />
          <el-button :loading="peerBusy" @click="handleAddPeer">添加</el-button>
        </div>
      </div>

      <div class="settings-row">
        <div class="settings-row-main">
          <div class="settings-row-label">网络诊断</div>
          <div class="settings-row-desc">
            {{ diagnosisText || "点「检查」逐项确认端口监听、房间配置与邻居握手" }}
          </div>
        </div>
        <div class="settings-row-control">
          <el-button :icon="Search" :loading="diagBusy" @click="handleDiagnose">检查</el-button>
        </div>
      </div>

      <div class="settings-row">
        <div class="settings-row-main">
          <div class="settings-row-label">同步方向</div>
          <div class="settings-row-desc">
            只发送 / 只接收时，反方向的内容不会流动；切回双向会把攒下的内容补齐
          </div>
        </div>
        <div class="settings-row-control">
          <el-radio-group
            :model-value="config.mode"
            size="small"
            @update:model-value="handleModeChange($event as SyncMode)"
          >
            <el-radio-button value="both">双向</el-radio-button>
            <el-radio-button value="send">只发送</el-radio-button>
            <el-radio-button value="receive">只接收</el-radio-button>
          </el-radio-group>
        </div>
      </div>

      <div class="settings-row">
        <div class="settings-row-main">
          <div class="settings-row-label">同步图片</div>
          <div class="settings-row-desc">
            图片压缩到 1280px 后加密上传，会明显增加流量和等待时间
          </div>
        </div>
        <div class="settings-row-control">
          <el-switch
            :model-value="config.syncImages"
            @update:model-value="handleImagesToggle(Boolean($event))"
          />
        </div>
      </div>
    </template>
  </div>
</template>

<style scoped>
.sync-self {
  margin-top: 2px;
  font-size: 12px;
  color: var(--el-text-color-placeholder);
}

.sync-code {
  display: inline-block;
  max-width: 240px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  padding: 5px 10px;
  border-radius: 6px;
  background: var(--el-fill-color-light);
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 12px;
  letter-spacing: 0.4px;
  vertical-align: middle;
  user-select: all;
}

.sync-code--short {
  max-width: none;
  padding: 6px 14px;
  font-size: 16px;
  font-weight: 600;
  letter-spacing: 2px;
}

.sync-warn {
  margin-left: 6px;
  color: var(--el-color-warning);
  vertical-align: -2px;
}

.sync-peers {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 6px;
}

.sync-advanced-row {
  cursor: pointer;
  user-select: none;
}

.sync-advanced-tag {
  margin-left: 8px;
  vertical-align: 1px;
}

.sync-advanced-arrow {
  margin-left: 4px;
  transition: transform 0.15s ease;
}

.sync-advanced-arrow.is-open {
  transform: rotate(180deg);
}
</style>
