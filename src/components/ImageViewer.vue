<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue";
import { Close, Download, FullScreen, Minus, Plus, RefreshRight } from "@element-plus/icons-vue";
import { closeImageViewer, imageViewerName, imageViewerSrc, imageViewerVisible } from "@/services/imageViewer";

/**
 * 全局图片预览器：全屏遮罩 + 顶部工具栏，支持缩放、旋转、下载。
 */

const visible = imageViewerVisible;
const imageSrc = imageViewerSrc;
const imageName = imageViewerName;

const scale = ref(1);
const rotation = ref(0);
const offsetX = ref(0);
const offsetY = ref(0);
const dragging = ref(false);

const MIN_SCALE = 0.2;
const MAX_SCALE = 8;
const ZOOM_STEP = 0.2;

let dragStartX = 0;
let dragStartY = 0;
let dragOriginX = 0;
let dragOriginY = 0;
let dragMoved = false;

const scaleLabel = computed(() => `${Math.round(scale.value * 100)}%`);

const imageStyle = computed(() => ({
  transform: `translate(${offsetX.value}px, ${offsetY.value}px) scale(${scale.value}) rotate(${rotation.value}deg)`
}));

function resetTransform() {
  scale.value = 1;
  rotation.value = 0;
  offsetX.value = 0;
  offsetY.value = 0;
  dragging.value = false;
  dragMoved = false;
}

watch(visible, (isOpen) => {
  resetTransform();
  if (isOpen) {
    window.addEventListener("keydown", handleKeydown);
  } else {
    window.removeEventListener("keydown", handleKeydown);
  }
});

const close = () => closeImageViewer();

function zoomIn() {
  scale.value = Math.min(MAX_SCALE, Number((scale.value + ZOOM_STEP).toFixed(2)));
}

function zoomOut() {
  scale.value = Math.max(MIN_SCALE, Number((scale.value - ZOOM_STEP).toFixed(2)));
}

function rotate() {
  rotation.value = (rotation.value + 90) % 360;
}

/** 复位缩放与位移，保留旋转角度 */
function resetView() {
  scale.value = 1;
  offsetX.value = 0;
  offsetY.value = 0;
}

/** 下载原图：文件名去掉非法字符，避免 Windows 报错 */
function download() {
  if (!imageSrc.value) return;
  const link = document.createElement("a");
  const safeName = imageName.value.replace(/[\\/:*?"<>|]/g, "_");
  link.download = `${safeName}.png`;
  link.href = imageSrc.value;
  link.click();
}

function handleWheel(event: WheelEvent) {
  event.preventDefault();
  const direction = event.deltaY < 0 ? 1 : -1;
  const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale.value + direction * ZOOM_STEP));
  const container = event.currentTarget as HTMLElement;
  const rect = container.getBoundingClientRect();
  const pointerX = event.clientX - rect.left - rect.width / 2;
  const pointerY = event.clientY - rect.top - rect.height / 2;
  const ratio = next / scale.value;
  offsetX.value = pointerX - (pointerX - offsetX.value) * ratio;
  offsetY.value = pointerY - (pointerY - offsetY.value) * ratio;
  scale.value = Number(next.toFixed(2));
}

function startDrag(event: PointerEvent) {
  if (event.button !== 0) return;
  dragging.value = true;
  dragMoved = false;
  dragStartX = event.clientX;
  dragStartY = event.clientY;
  dragOriginX = offsetX.value;
  dragOriginY = offsetY.value;
  (event.target as HTMLElement).setPointerCapture?.(event.pointerId);
}

function moveDrag(event: PointerEvent) {
  if (!dragging.value) return;
  const dx = event.clientX - dragStartX;
  const dy = event.clientY - dragStartY;
  if (Math.hypot(dx, dy) >= 4) {
    dragMoved = true;
  }
  offsetX.value = dragOriginX + dx;
  offsetY.value = dragOriginY + dy;
}

function endDrag() {
  dragging.value = false;
}

function handleStageClick(event: MouseEvent) {
  if (event.target === event.currentTarget && !dragMoved) {
    close();
  }
  dragMoved = false;
}

function handleKeydown(event: KeyboardEvent) {
  if (!visible.value) return;
  const moveStep = 40;
  switch (event.key) {
    case "Escape":
      event.preventDefault();
      close();
      break;
    case "+":
    case "=":
      event.preventDefault();
      zoomIn();
      break;
    case "-":
      event.preventDefault();
      zoomOut();
      break;
    case "0":
      event.preventDefault();
      resetView();
      break;
    case "r":
    case "R":
      event.preventDefault();
      rotate();
      break;
    case "ArrowLeft":
      event.preventDefault();
      offsetX.value += moveStep;
      break;
    case "ArrowRight":
      event.preventDefault();
      offsetX.value -= moveStep;
      break;
    case "ArrowUp":
      event.preventDefault();
      offsetY.value += moveStep;
      break;
    case "ArrowDown":
      event.preventDefault();
      offsetY.value -= moveStep;
      break;
    default:
      break;
  }
}

onBeforeUnmount(() => {
  window.removeEventListener("keydown", handleKeydown);
});
</script>

<template>
  <Transition name="viewer-fade">
    <div
      v-if="visible"
      class="image-viewer"
      role="dialog"
      aria-modal="true"
      :aria-label="imageName"
      @wheel="handleWheel"
    >
      <div class="viewer-mask" aria-hidden="true"></div>

      <div class="viewer-toolbar">
        <span class="viewer-name" :title="imageName">{{ imageName }}</span>
        <div class="viewer-controls">
          <button type="button" class="viewer-btn" title="缩小 (-)" @click="zoomOut">
            <el-icon :size="16"><Minus /></el-icon>
          </button>
          <span class="viewer-scale">{{ scaleLabel }}</span>
          <button type="button" class="viewer-btn" title="放大 (+)" @click="zoomIn">
            <el-icon :size="16"><Plus /></el-icon>
          </button>
          <button type="button" class="viewer-btn" title="复位 (0)" @click="resetView">
            <el-icon :size="16"><FullScreen /></el-icon>
          </button>
          <button type="button" class="viewer-btn" title="旋转 90° (R)" @click="rotate">
            <el-icon :size="16"><RefreshRight /></el-icon>
          </button>
          <button type="button" class="viewer-btn" title="下载原图" @click="download">
            <el-icon :size="16"><Download /></el-icon>
          </button>
          <button type="button" class="viewer-btn viewer-btn-close" title="关闭 (Esc)" @click="close">
            <el-icon :size="16"><Close /></el-icon>
          </button>
        </div>
      </div>

      <!-- 点击空白区域关闭，点击/拖拽图片本体平移，双击复位 -->
      <div
        class="viewer-stage"
        :class="{ 'is-dragging': dragging }"
        @click="handleStageClick"
        @pointerdown="startDrag"
        @pointermove="moveDrag"
        @pointerup="endDrag"
        @pointercancel="endDrag"
        @dblclick="resetView"
      >
        <img
          v-if="imageSrc"
          :src="imageSrc"
          :alt="imageName"
          class="viewer-image"
          :style="imageStyle"
          draggable="false"
        />
      </div>

      <div class="viewer-hint">滚轮缩放 · 拖动平移 · 点击空白或 Esc 关闭</div>
    </div>
  </Transition>
</template>

<style scoped>
.image-viewer {
  position: fixed;
  inset: 0;
  z-index: 3000;
  display: flex;
  flex-direction: column;
}

.viewer-mask {
  position: absolute;
  inset: 0;
  background: rgba(12, 14, 18, 0.88);
  backdrop-filter: blur(2px);
}

.viewer-toolbar {
  position: relative;
  z-index: 2;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 12px;
  background: rgba(24, 26, 32, 0.92);
  border-bottom: 1px solid rgba(255, 255, 255, 0.08);
}

.viewer-name {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  color: rgba(255, 255, 255, 0.82);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.viewer-controls {
  display: flex;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}

.viewer-scale {
  min-width: 44px;
  text-align: center;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.82);
  font-variant-numeric: tabular-nums;
}

.viewer-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 30px;
  height: 30px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: rgba(255, 255, 255, 0.82);
  cursor: pointer;
  transition: background-color 0.12s ease, color 0.12s ease;
}

.viewer-btn:hover {
  background: rgba(255, 255, 255, 0.12);
  color: #ffffff;
}

.viewer-btn-close:hover {
  background: #c42b1c;
  color: #ffffff;
}

.viewer-stage {
  position: relative;
  z-index: 1;
  flex: 1;
  min-height: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  cursor: grab;
  touch-action: none;
}

.viewer-stage.is-dragging {
  cursor: grabbing;
}

.viewer-image {
  max-width: 92%;
  max-height: 92%;
  object-fit: contain;
  user-select: none;
  will-change: transform;
}

.viewer-hint {
  position: relative;
  z-index: 2;
  padding: 8px 14px;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.58);
  text-align: center;
  background: rgba(24, 26, 32, 0.6);
}

.viewer-fade-enter-active,
.viewer-fade-leave-active {
  transition: opacity 0.16s ease;
}

.viewer-fade-enter-from,
.viewer-fade-leave-to {
  opacity: 0;
}
</style>
