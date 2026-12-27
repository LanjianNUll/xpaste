<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

/**
 * 截图浮层。
 *
 * 画面在按下快捷键的那一刻就已经被 Rust 冻结好了，这里只做三件事：
 * 把冻结帧铺满窗口、让用户拖出选区、把选区和标注合成为最终图片交给 Rust。
 *
 * 流畅度的关键是选区期间不重绘整张图：四周的暗化用超大 box-shadow 一次完成，
 * 拖动时浏览器只重排一个矩形，4K/5K 屏上也不会掉帧。标注画在一块只覆盖选区的
 * 画布上，尺寸与最终出图逐像素一致——预览里看到的粗细、字号就是截出来的那份。
 */

interface FramePayload {
  dataUrl: string;
  width: number;
  height: number;
}

type ToolId = "arrow" | "rect" | "text" | "mosaic";

interface Point {
  x: number;
  y: number;
}

interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface Shape {
  tool: ToolId;
  color: string;
  /** 起止点，整块冻结帧上的物理像素 */
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  /** 描边粗细 / 字号 / 马赛克块边长，物理像素 */
  size: number;
  text?: string;
}

/** 标注尺寸按屏幕观感给（CSS 像素），落图时再乘缩放系数换成物理像素 */
const STROKE_CSS = 3;
const FONT_CSS = 18;
const MOSAIC_CSS = 12;
const LINE_HEIGHT = 1.3;
const MIN_SHAPE_PX = 4;
const FONT_FAMILY =
  '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif';

const TOOLS: { id: ToolId; label: string; paths: string[] }[] = [
  { id: "arrow", label: "箭头", paths: ["M3 13L13 3", "M13 8.2V3H7.8"] },
  { id: "rect", label: "矩形", paths: ["M2.5 4.5h11v7h-11z"] },
  { id: "text", label: "文字", paths: ["M3 4h10", "M8 4v9"] },
  {
    id: "mosaic",
    label: "马赛克",
    paths: [
      "M2.5 2.5h11v11h-11z",
      "M6.2 2.5v11",
      "M9.8 2.5v11",
      "M2.5 6.2h11",
      "M2.5 9.8h11"
    ]
  }
];

const COLORS = ["#ff3b30", "#ffcc00", "#34c759", "#0a84ff", "#ffffff"];

const frame = ref<FramePayload | null>(null);
/** 页面上那张冻结帧 <img>：画马赛克、合成最终图片都直接用它，不再另外解码一份 */
const frameEl = ref<HTMLImageElement | null>(null);
const frameReady = ref(false);
/** 冻结帧送到了但 <img> 解码失败：此时窗口是纯黑的，必须把错误面板顶出来 */
const frameFailed = ref(false);
const errorMessage = ref("");
const committing = ref(false);

/** 把浮层里的关键节点写进应用日志：帧有没有送到、<img> 有没有解码成功都只发生在 WebView 里 */
function logUi(message: string) {
  void invoke("capture_log", { message }).catch(() => {});
}

/** 拖拽起点与当前点，单位是窗口内的 CSS 像素 */
const dragStart = ref<Point | null>(null);
const dragCurrent = ref<Point | null>(null);
/** 拖拽结束后定下来的选区（CSS 像素） */
const selection = ref<Rect | null>(null);
/** 正在拖拽中的标注，松开鼠标时才落进 shapes */
const draft = ref<Shape | null>(null);

const tool = ref<ToolId | null>(null);
const color = ref(COLORS[0]);
const shapes = ref<Shape[]>([]);
const redoStack = ref<Shape[]>([]);
/** 文字标注的输入草稿：锚点用物理像素，值随输入变化 */
const textDraft = ref<{ x1: number; y1: number; value: string } | null>(null);

const previewCanvas = ref<HTMLCanvasElement | null>(null);
const textInput = ref<HTMLTextAreaElement | null>(null);
const toolbarRef = ref<HTMLElement | null>(null);
const toolbarWidth = ref(520);
const toolbarHeight = ref(40);
/** 响应窗口 resize，避免首次打开或切换显示器时沿用旧视口尺寸导致裁剪/标注错位 */
const viewportWidth = ref(Math.max(1, window.innerWidth));
const viewportHeight = ref(Math.max(1, window.innerHeight));
let loadRequestId = 0;
let previewRafId: number | null = null;

function syncViewportSize() {
  viewportWidth.value = Math.max(1, window.innerWidth);
  viewportHeight.value = Math.max(1, window.innerHeight);
}

const isDragging = computed(() => dragStart.value !== null && dragCurrent.value !== null);

/** 只有"没选工具时拖拽"才算重新框选；拿着工具拖是在画标注，选区边框不能跟着变 */
const isSelecting = computed(() => !tool.value && isDragging.value);

/** 正在框选时的实时选区（未松开鼠标） */
const liveSelection = computed(() => {
  if (!isSelecting.value || !dragStart.value || !dragCurrent.value) return null;
  return normalize(dragStart.value, dragCurrent.value);
});

/** 当前显示的选区：框选中用实时值，其余用定稿值 */
const activeSelection = computed(() => liveSelection.value ?? selection.value);

/** 窗口 CSS 像素 → 原图像素 的换算系数 */
const ratioX = computed(() => (frame.value ? frame.value.width / viewportWidth.value : 1));
const ratioY = computed(() => (frame.value ? frame.value.height / viewportHeight.value : 1));

/** 选区在原图上的裁剪矩形：最终出图、预览画布都以它为准，两边因此逐像素对齐 */
const cropRect = computed<Rect | null>(() => {
  const rect = selection.value;
  const source = frame.value;
  if (!rect || !source) return null;
  const x = clamp(Math.round(rect.x * ratioX.value), 0, source.width - 1);
  const y = clamp(Math.round(rect.y * ratioY.value), 0, source.height - 1);
  const width = Math.min(Math.round(rect.width * ratioX.value), source.width - x);
  const height = Math.min(Math.round(rect.height * ratioY.value), source.height - y);
  if (width < 1 || height < 1) return null;
  return { x, y, width, height };
});

/** 选区在原图上的尺寸，用来显示"截出来到底多大" */
const selectionImageSize = computed(() => {
  if (cropRect.value) return { width: cropRect.value.width, height: cropRect.value.height };
  const rect = activeSelection.value;
  if (!rect || !frame.value) return null;
  return {
    width: Math.max(1, Math.round(rect.width * ratioX.value)),
    height: Math.max(1, Math.round(rect.height * ratioY.value))
  };
});

const isMac = /Macintosh|Mac OS X/i.test(navigator.userAgent);

function clamp(value: number, min: number, max: number) {
  return Math.min(Math.max(value, min), max);
}

function normalize(a: Point, b: Point): Rect {
  const x = Math.max(0, Math.min(a.x, b.x));
  const y = Math.max(0, Math.min(a.y, b.y));
  const width = Math.min(Math.abs(b.x - a.x), viewportWidth.value - x);
  const height = Math.min(Math.abs(b.y - a.y), viewportHeight.value - y);
  return { x, y, width, height };
}

function toImage(point: Point): Point {
  return { x: point.x * ratioX.value, y: point.y * ratioY.value };
}

function fontOf(sizePx: number) {
  return `${sizePx}px ${FONT_FAMILY}`;
}

function pointInSelection(x: number, y: number) {
  const rect = selection.value;
  if (!rect) return false;
  return x >= rect.x && x <= rect.x + rect.width && y >= rect.y && y <= rect.y + rect.height;
}

/** 标注只画在选区里：拖过界时把终点钳回来，落在选区外的内容本来也截不出去 */
function clampToSelection(x: number, y: number): Point {
  const rect = selection.value;
  if (!rect) return { x, y };
  return { x: clamp(x, rect.x, rect.x + rect.width), y: clamp(y, rect.y, rect.y + rect.height) };
}

function shapeSize(id: ToolId) {
  const css = id === "mosaic" ? MOSAIC_CSS : STROKE_CSS;
  return Math.max(1, Math.round(css * ratioX.value));
}

function resetSession() {
  errorMessage.value = "";
  committing.value = false;
  frameReady.value = false;
  frameFailed.value = false;
  dragStart.value = null;
  dragCurrent.value = null;
  selection.value = null;
  draft.value = null;
  tool.value = null;
  shapes.value = [];
  redoStack.value = [];
  textDraft.value = null;
}

async function loadFrame() {
  const requestId = ++loadRequestId;
  syncViewportSize();
  resetSession();
  try {
    const payload = await invoke<FramePayload | null>("capture_frame");
    if (requestId !== loadRequestId) return;
    if (!payload) {
      frame.value = null;
      errorMessage.value = "没有取到屏幕画面";
      logUi("loadFrame: payload=null");
      return;
    }
    if (typeof payload.dataUrl !== "string" || payload.dataUrl.length === 0) {
      frame.value = null;
      frameFailed.value = true;
      errorMessage.value = "截图画面数据异常";
      logUi(`loadFrame: payload 缺少 dataUrl，实际字段=[${Object.keys(payload).join(",")}]`);
      return;
    }
    frame.value = payload;
    logUi(
      `loadFrame: payload ${payload.width}x${payload.height} url=${Math.round(payload.dataUrl.length / 1024)}KB`
    );
    await nextTick();
    if (requestId !== loadRequestId) return;
    if (frameEl.value?.complete && frameEl.value.naturalWidth > 0) frameReady.value = true;
  } catch (err) {
    if (requestId !== loadRequestId) return;
    frame.value = null;
    errorMessage.value = String(err);
    logUi(`loadFrame: invoke failed ${String(err)}`);
  }
}

function handleFrameLoad() {
  const el = frameEl.value;
  const rect = el?.getBoundingClientRect();
  logUi(
    `img load: natural=${el?.naturalWidth}x${el?.naturalHeight} rect=${Math.round(rect?.width ?? 0)}x${Math.round(rect?.height ?? 0)} viewport=${window.innerWidth}x${window.innerHeight}`
  );
  frameFailed.value = false;
  frameReady.value = true;
}

function handleFrameError() {
  frameReady.value = false;
  frameFailed.value = true;
  errorMessage.value = "截图画面解码失败";
  logUi("img error: 冻结帧无法解码");
}

/** 可用于绘制的冻结帧：没加载完之前不画，免得把半张图合进出图结果 */
function frameSource() {
  return frameReady.value ? frameEl.value : null;
}

/* ── 绘制 ─────────────────────────────────────────────────────────────── */

let scratch: HTMLCanvasElement | null = null;

/** 临时画布：量文字宽度、画马赛克时的小图都用它 */
function scratchCanvas() {
  if (!scratch) scratch = document.createElement("canvas");
  return scratch;
}

function drawArrow(ctx: CanvasRenderingContext2D, shape: Shape) {
  const dx = shape.x2 - shape.x1;
  const dy = shape.y2 - shape.y1;
  const length = Math.hypot(dx, dy);
  if (length < 1) return;
  const angle = Math.atan2(dy, dx);
  const head = shape.size * 4.5;
  const spread = Math.PI / 7;

  ctx.lineWidth = shape.size;
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  ctx.strokeStyle = shape.color;
  ctx.fillStyle = shape.color;

  // 线身收在箭头内部：顶到尖端的话，圆头线帽会从箭头尖上戳出去一截
  const body = Math.max(0, length - head * 0.6);
  ctx.beginPath();
  ctx.moveTo(shape.x1, shape.y1);
  ctx.lineTo(shape.x1 + Math.cos(angle) * body, shape.y1 + Math.sin(angle) * body);
  ctx.stroke();

  ctx.beginPath();
  ctx.moveTo(shape.x2, shape.y2);
  ctx.lineTo(shape.x2 - head * Math.cos(angle - spread), shape.y2 - head * Math.sin(angle - spread));
  ctx.lineTo(shape.x2 - head * Math.cos(angle + spread), shape.y2 - head * Math.sin(angle + spread));
  ctx.closePath();
  ctx.fill();
}

function drawRect(ctx: CanvasRenderingContext2D, shape: Shape) {
  const x = Math.min(shape.x1, shape.x2);
  const y = Math.min(shape.y1, shape.y2);
  const width = Math.abs(shape.x2 - shape.x1);
  const height = Math.abs(shape.y2 - shape.y1);
  if (width < 1 || height < 1) return;
  ctx.lineWidth = shape.size;
  ctx.lineJoin = "round";
  ctx.strokeStyle = shape.color;
  ctx.strokeRect(x, y, width, height);
}

/**
 * 马赛克：先把这一块缩小到"每块一个像素"，再关掉插值放大回去。
 * 缩小时开着插值做平均，出来才是均匀的色块而不是简单的最近邻取样。
 */
function drawMosaic(ctx: CanvasRenderingContext2D, shape: Shape) {
  const source = frameSource();
  if (!source) return;
  const x = Math.min(shape.x1, shape.x2);
  const y = Math.min(shape.y1, shape.y2);
  const width = Math.abs(shape.x2 - shape.x1);
  const height = Math.abs(shape.y2 - shape.y1);
  if (width < 1 || height < 1) return;

  const cols = Math.max(1, Math.round(width / shape.size));
  const rows = Math.max(1, Math.round(height / shape.size));
  const small = scratchCanvas();
  small.width = cols;
  small.height = rows;
  const smallCtx = small.getContext("2d");
  if (!smallCtx) return;
  smallCtx.imageSmoothingEnabled = true;
  smallCtx.clearRect(0, 0, cols, rows);
  smallCtx.drawImage(source, x, y, width, height, 0, 0, cols, rows);

  ctx.imageSmoothingEnabled = false;
  ctx.drawImage(small, 0, 0, cols, rows, x, y, width, height);
  ctx.imageSmoothingEnabled = true;
}

function drawText(ctx: CanvasRenderingContext2D, shape: Shape) {
  const text = shape.text ?? "";
  if (!text) return;
  ctx.save();
  ctx.font = fontOf(shape.size);
  ctx.textBaseline = "top";
  ctx.fillStyle = shape.color;
  // 浅色背景上白字会糊掉，一圈很淡的阴影保证任何底色下都读得出来
  ctx.shadowColor = "rgba(0, 0, 0, 0.45)";
  ctx.shadowBlur = shape.size * 0.18;
  text.split("\n").forEach((line, index) => {
    ctx.fillText(line, shape.x1, shape.y1 + index * shape.size * LINE_HEIGHT);
  });
  ctx.restore();
}

function drawShape(ctx: CanvasRenderingContext2D, shape: Shape) {
  ctx.save();
  try {
    switch (shape.tool) {
      case "arrow":
        drawArrow(ctx, shape);
        break;
      case "rect":
        drawRect(ctx, shape);
        break;
      case "mosaic":
        drawMosaic(ctx, shape);
        break;
      case "text":
        drawText(ctx, shape);
        break;
    }
  } finally {
    ctx.restore();
  }
}

/**
 * 把标注画进一块"以裁剪矩形左上角为原点"的画布。
 * `clear` 为 false 时保留调用方已经铺好的底图（合成最终图片时用）。
 */
function drawShapes(
  ctx: CanvasRenderingContext2D,
  crop: Rect,
  includeDraft: boolean,
  clear: boolean
) {
  ctx.save();
  if (clear) ctx.clearRect(0, 0, crop.width, crop.height);
  ctx.beginPath();
  ctx.rect(0, 0, crop.width, crop.height);
  ctx.clip();
  ctx.translate(-crop.x, -crop.y);
  for (const shape of shapes.value) drawShape(ctx, shape);
  if (includeDraft && draft.value) drawShape(ctx, draft.value);
  ctx.restore();
}

function renderPreview() {
  const canvas = previewCanvas.value;
  const crop = cropRect.value;
  if (!canvas || !crop) return;
  // 改尺寸会顺带清空画布并重置状态，所以只在尺寸真的变了时才赋值
  if (canvas.width !== crop.width) canvas.width = crop.width;
  if (canvas.height !== crop.height) canvas.height = crop.height;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  drawShapes(ctx, crop, true, true);
}

function scheduleRenderPreview() {
  if (previewRafId !== null) return;
  previewRafId = window.requestAnimationFrame(() => {
    previewRafId = null;
    renderPreview();
  });
}

// 用浅监听 + rAF 合并每帧绘制，避免 mousemove 高频触发深度遍历和重复画马赛克
watch([() => shapes.value.length, draft, cropRect, frameReady], scheduleRenderPreview, {
  flush: "post"
});

/** 裁剪矩形 + 标注 → 一张 PNG data URL */
function compose(crop: Rect): string {
  const source = frameSource();
  const canvas = document.createElement("canvas");
  canvas.width = crop.width;
  canvas.height = crop.height;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("无法创建画布");
  if (!source) throw new Error("截图画面尚未就绪");
  ctx.drawImage(
    source,
    crop.x,
    crop.y,
    crop.width,
    crop.height,
    0,
    0,
    crop.width,
    crop.height
  );
  drawShapes(ctx, crop, false, false);
  return canvas.toDataURL("image/png");
}

/* ── 交互 ─────────────────────────────────────────────────────────────── */

function pushShape(shape: Shape) {
  shapes.value.push(shape);
  redoStack.value = [];
}

function undo() {
  const shape = shapes.value.pop();
  if (shape) redoStack.value.push(shape);
}

function redo() {
  const shape = redoStack.value.pop();
  if (shape) shapes.value.push(shape);
}

function toggleTool(id: ToolId) {
  if (textDraft.value) commitTextDraft();
  tool.value = tool.value === id ? null : id;
}

function handleMouseDown(event: MouseEvent) {
  if (event.button !== 0 || !frame.value || textDraft.value) return;
  const point = { x: event.clientX, y: event.clientY };

  if (tool.value && selection.value) {
    // 工具已激活：只有落在选区内的按下才算画标注。点在选区外不重新框选，
    // 免得已经画好的标注被一次误触清空。
    if (!pointInSelection(point.x, point.y)) return;
    const activeTool = tool.value;
    dragStart.value = point;
    dragCurrent.value = point;
    if (activeTool !== "text") {
      const from = toImage(point);
      draft.value = {
        tool: activeTool,
        color: color.value,
        x1: from.x,
        y1: from.y,
        x2: from.x,
        y2: from.y,
        size: shapeSize(activeTool)
      };
    }
    return;
  }

  // 重新框选：旧标注是画在旧选区上的，跟着一起作废
  selection.value = null;
  shapes.value = [];
  redoStack.value = [];
  dragStart.value = point;
  dragCurrent.value = point;
}

function handleMouseMove(event: MouseEvent) {
  if (!dragStart.value) return;
  const point = { x: event.clientX, y: event.clientY };
  dragCurrent.value = point;
  if (draft.value) {
    const clamped = clampToSelection(point.x, point.y);
    const to = toImage(clamped);
    draft.value = { ...draft.value, x2: to.x, y2: to.y };
  }
}

function handleMouseUp(event: MouseEvent) {
  const start = dragStart.value;
  if (!start) return;
  const end = { x: event.clientX, y: event.clientY };
  const pending = draft.value;
  dragStart.value = null;
  dragCurrent.value = null;
  draft.value = null;

  if (pending) {
    const dx = Math.abs(pending.x2 - pending.x1);
    const dy = Math.abs(pending.y2 - pending.y1);
    const valid =
      pending.tool === "rect" || pending.tool === "mosaic"
        ? dx >= MIN_SHAPE_PX && dy >= MIN_SHAPE_PX
        : Math.hypot(dx, dy) >= MIN_SHAPE_PX;
    if (valid) {
      pushShape(pending);
    }
    return;
  }

  if (tool.value === "text") {
    void startTextDraft(clampToSelection(start.x, start.y));
    return;
  }

  const rect = normalize(start, end);
  // 太小的选区多半是误触（手抖点了一下），直接丢弃，避免工具条突然弹出来。
  selection.value = rect.width < 4 || rect.height < 4 ? null : rect;
}

async function startTextDraft(point: Point) {
  const anchor = toImage(point);
  textDraft.value = { x1: anchor.x, y1: anchor.y, value: "" };
  await nextTick();
  textInput.value?.focus();
}

function commitTextDraft() {
  const current = textDraft.value;
  if (!current) return;
  textDraft.value = null;
  const value = current.value.replace(/\s+$/, "");
  if (!value.trim()) return;
  pushShape({
    tool: "text",
    color: color.value,
    x1: current.x1,
    y1: current.y1,
    x2: current.x1,
    y2: current.y1,
    size: Math.max(1, Math.round(FONT_CSS * ratioX.value)),
    text: value
  });
}

function discardTextDraft() {
  textDraft.value = null;
}

function handleTextKeyDown(event: KeyboardEvent) {
  // 中文/日文/韩文输入法选词按回车时不能直接提交文字标注
  if (event.isComposing || event.keyCode === 229) return;
  if (event.key === "Enter" && !event.shiftKey) {
    event.preventDefault();
    commitTextDraft();
    return;
  }
  if (event.key === "Escape") {
    event.preventDefault();
    discardTextDraft();
  }
}

function measureTextWidth(text: string) {
  const ctx = scratchCanvas().getContext("2d");
  if (!ctx) return text.length * FONT_CSS;
  ctx.font = fontOf(FONT_CSS);
  let widest = 0;
  for (const line of text.split("\n")) {
    widest = Math.max(widest, ctx.measureText(line).width);
  }
  return widest;
}

/** 输入框跟着内容长，同时限制在选区边界内，避免超出选区被静默裁切 */
const textDraftStyle = computed(() => {
  const current = textDraft.value;
  if (!current) return {};
  const left = current.x1 / ratioX.value;
  const top = current.y1 / ratioY.value;
  const sel = selection.value;
  const maxWidth = sel ? Math.max(48, sel.x + sel.width - left) : viewportWidth.value - left;
  const maxHeight = sel ? Math.max(28, sel.y + sel.height - top) : viewportHeight.value - top;
  const lines = Math.max(1, current.value.split("\n").length);
  const desiredWidth = Math.max(48, measureTextWidth(current.value) + 12);
  const desiredHeight = lines * FONT_CSS * LINE_HEIGHT + 6;
  return {
    left: `${left}px`,
    top: `${top}px`,
    width: `${Math.min(desiredWidth, maxWidth)}px`,
    height: `${Math.min(desiredHeight, maxHeight)}px`,
    color: color.value
  };
});

async function commit() {
  const crop = cropRect.value;
  if (!crop || committing.value) return;
  if (textDraft.value) commitTextDraft();
  committing.value = true;
  errorMessage.value = "";
  try {
    if (shapes.value.length === 0) {
      await invoke("capture_commit", {
        x: crop.x,
        y: crop.y,
        width: crop.width,
        height: crop.height
      });
    } else {
      await invoke("capture_commit_image", { dataUrl: compose(crop) });
    }
    // 成功后清空冻结帧与选区，既释放内存，又避免下次打开闪烁上一张截图
    resetSession();
    frame.value = null;
  } catch (err) {
    // 剪贴板短暂被占用时不清空 frame/shapes，允许用户再点一次「复制」重试
    errorMessage.value = String(err);
  } finally {
    committing.value = false;
  }
}

async function cancel() {
  resetSession();
  frame.value = null;
  await invoke("capture_cancel");
}

async function openScreenRecordingSettings() {
  try {
    await invoke("open_screen_recording_settings");
  } catch {
    // 打不开设置页时用户仍可手动前往，错误无需再叠加一层提示
  }
  await cancel();
}

function handleKeyDown(event: KeyboardEvent) {
  // 正在输入文字时，按键归输入框管
  if (textDraft.value) return;

  if (event.key === "Escape") {
    event.preventDefault();
    void cancel();
    return;
  }
  if (event.key === "Enter" && selection.value) {
    event.preventDefault();
    void commit();
    return;
  }

  const mod = event.metaKey || event.ctrlKey;
  if (!mod) return;
  const key = event.key.toLowerCase();
  if (key === "z") {
    event.preventDefault();
    if (event.shiftKey) redo();
    else undo();
  } else if (key === "y") {
    event.preventDefault();
    redo();
  }
}

/** 工具条放在选区下方；下方放不下就翻到上方，左右不出屏 */
const toolbarStyle = computed(() => {
  const rect = selection.value;
  if (!rect) return {};
  const gap = 10;
  const below = rect.y + rect.height + gap;
  const top =
    below + toolbarHeight.value <= viewportHeight.value
      ? below
      : rect.y - gap - toolbarHeight.value;
  const left = clamp(rect.x, 8, Math.max(8, viewportWidth.value - toolbarWidth.value - 8));
  return { left: `${left}px`, top: `${Math.max(8, top)}px` };
});

// 工具条按钮数量是固定的，量一次就够；但它随选区出现，所以挂在 selection 上量
watch(
  selection,
  async () => {
    await nextTick();
    if (!toolbarRef.value) return;
    toolbarWidth.value = toolbarRef.value.offsetWidth;
    toolbarHeight.value = toolbarRef.value.offsetHeight;
  },
  { flush: "post" }
);

let unlistenShown: (() => void) | null = null;
let unlistenFailed: (() => void) | null = null;

onMounted(async () => {
  window.addEventListener("keydown", handleKeyDown);
  window.addEventListener("mousemove", handleMouseMove);
  window.addEventListener("mouseup", handleMouseUp);
  window.addEventListener("resize", syncViewportSize);
  unlistenShown = await listen("capture://shown", () => {
    syncViewportSize();
    logUi(`event shown: viewport=${window.innerWidth}x${window.innerHeight}`);
    void loadFrame();
  });
  unlistenFailed = await listen<string>("capture://failed", (event) => {
    resetSession();
    frame.value = null;
    errorMessage.value = event.payload;
    logUi(`event failed: ${event.payload}`);
  });
  logUi(`mounted: viewport=${window.innerWidth}x${window.innerHeight} dpr=${window.devicePixelRatio}`);
  await loadFrame();
});

onBeforeUnmount(() => {
  window.removeEventListener("keydown", handleKeyDown);
  window.removeEventListener("mousemove", handleMouseMove);
  window.removeEventListener("mouseup", handleMouseUp);
  window.removeEventListener("resize", syncViewportSize);
  if (previewRafId !== null) {
    window.cancelAnimationFrame(previewRafId);
    previewRafId = null;
  }
  unlistenShown?.();
  unlistenFailed?.();
});
</script>

<template>
  <div
    class="capture-root"
    :class="{ 'is-dragging': isDragging }"
    @mousedown="handleMouseDown"
  >
    <!-- 冻结帧铺满整块显示器；标注和出图都直接复用这张图，不另外解码一份 -->
    <img
      v-if="frame && !frameFailed"
      ref="frameEl"
      class="frozen-frame"
      :src="frame.dataUrl"
      alt=""
      draggable="false"
      @load="handleFrameLoad"
      @error="handleFrameError"
    />

    <!-- 抓屏失败（多半是 macOS 缺「屏幕录制」权限），或冻结帧送到了但解码失败 -->
    <div v-if="!frame || frameFailed" class="capture-error" @mousedown.stop>
      <div class="capture-error-title">无法截图</div>
      <div class="capture-error-desc">{{ errorMessage || "没有取到屏幕画面" }}</div>
      <div class="capture-error-actions">
        <button v-if="isMac" type="button" class="btn primary" @click="openScreenRecordingSettings">
          打开系统设置
        </button>
        <button type="button" class="btn" @click="cancel">关闭</button>
      </div>
      <div class="capture-error-hint">Esc 关闭</div>
    </div>

    <template v-if="frame && !frameFailed">
      <!-- 选区：四周的暗化由超大 box-shadow 完成，拖动时只重排这一个元素 -->
      <div
        v-if="activeSelection"
        class="selection"
        :style="{
          left: `${activeSelection.x}px`,
          top: `${activeSelection.y}px`,
          width: `${activeSelection.width}px`,
          height: `${activeSelection.height}px`
        }"
      >
        <div
          v-if="selectionImageSize"
          class="selection-size"
          :class="{ 'is-inside': activeSelection.y < 28 }"
        >
          {{ selectionImageSize.width }} × {{ selectionImageSize.height }}
        </div>
      </div>

      <!-- 标注层：只盖住选区，画布尺寸与最终出图一致 -->
      <canvas
        v-if="selection && cropRect"
        ref="previewCanvas"
        class="annotation"
        :style="{
          left: `${selection.x}px`,
          top: `${selection.y}px`,
          width: `${selection.width}px`,
          height: `${selection.height}px`
        }"
      ></canvas>

      <!-- 文字标注的输入框：字号、字体与画布保持一致，输完回车就落成图形 -->
      <textarea
        v-if="textDraft"
        ref="textInput"
        v-model="textDraft.value"
        class="text-input"
        :style="textDraftStyle"
        wrap="off"
        spellcheck="false"
        @keydown.stop="handleTextKeyDown"
        @blur="commitTextDraft"
      ></textarea>

      <div v-if="!activeSelection" class="hint">拖拽选择区域 · Esc 取消</div>

      <!-- 工具条：mousedown 要拦住，否则点按钮会被当成重新开始拖拽 -->
      <div
        v-if="selection"
        ref="toolbarRef"
        class="toolbar"
        :style="toolbarStyle"
        @mousedown.stop
      >
        <div class="tool-group">
          <button
            v-for="item in TOOLS"
            :key="item.id"
            type="button"
            class="tool-btn"
            :class="{ active: tool === item.id }"
            :title="item.label"
            @click="toggleTool(item.id)"
          >
            <svg class="icon" viewBox="0 0 16 16">
              <path v-for="d in item.paths" :key="d" :d="d" />
            </svg>
          </button>
        </div>

        <div class="divider"></div>

        <div class="tool-group">
          <button
            v-for="item in COLORS"
            :key="item"
            type="button"
            class="color-btn"
            :class="{ active: color === item }"
            :style="{ background: item }"
            :title="item"
            @mousedown.prevent
            @click="color = item"
          ></button>
        </div>

        <div class="divider"></div>

        <div class="tool-group">
          <button
            type="button"
            class="tool-btn"
            :disabled="shapes.length === 0"
            title="撤销 (Ctrl/⌘ + Z)"
            @click="undo"
          >
            <svg class="icon" viewBox="0 0 16 16">
              <path d="M6 4L3 7l3 3" />
              <path d="M3 7h6.5a3.5 3.5 0 010 7H7" />
            </svg>
          </button>
          <button
            type="button"
            class="tool-btn"
            :disabled="redoStack.length === 0"
            title="重做 (Ctrl/⌘ + Shift + Z)"
            @click="redo"
          >
            <svg class="icon" viewBox="0 0 16 16">
              <path d="M10 4l3 3-3 3" />
              <path d="M13 7H6.5a3.5 3.5 0 000 7H9" />
            </svg>
          </button>
        </div>

        <div class="divider"></div>

        <div v-if="errorMessage && frame && !frameFailed" class="commit-error">{{ errorMessage }}</div>
        <button type="button" class="btn primary" :disabled="committing" @click="commit">
          {{ committing ? "处理中…" : "复制" }}
        </button>
        <button type="button" class="btn" @click="cancel">取消</button>
      </div>
    </template>
  </div>
</template>

<style scoped>
.capture-root {
  position: fixed;
  inset: 0;
  overflow: hidden;
  cursor: crosshair;
  user-select: none;
  background: #000;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei",
    sans-serif;
}

.frozen-frame {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  object-fit: fill;
  pointer-events: none;
}

.selection {
  position: absolute;
  box-sizing: border-box;
  border: 1px solid #ffffff;
  box-shadow: 0 0 0 99999px rgba(0, 0, 0, 0.45);
  pointer-events: none;
}

.selection-size {
  position: absolute;
  left: 0;
  top: -24px;
  padding: 2px 6px;
  border-radius: 4px;
  background: rgba(0, 0, 0, 0.72);
  color: #fff;
  font-size: 12px;
  line-height: 16px;
  white-space: nowrap;
}

.selection-size.is-inside {
  top: 4px;
  left: 4px;
}

.commit-error {
  max-width: 200px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: #ff6961;
  font-size: 12px;
}

.annotation {
  position: absolute;
  pointer-events: none;
}

.text-input {
  position: absolute;
  box-sizing: border-box;
  margin: 0;
  padding: 0;
  border: none;
  outline: 1px dashed rgba(255, 255, 255, 0.7);
  background: rgba(0, 0, 0, 0.25);
  font-family: inherit;
  font-size: 18px;
  line-height: 1.3;
  resize: none;
  overflow: hidden;
  white-space: pre;
  caret-color: #ffffff;
  cursor: text;
}

.hint {
  position: absolute;
  left: 50%;
  top: 24px;
  transform: translateX(-50%);
  padding: 6px 14px;
  border-radius: 999px;
  background: rgba(0, 0, 0, 0.6);
  color: #fff;
  font-size: 13px;
  pointer-events: none;
}

.toolbar {
  position: absolute;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 8px;
  border-radius: 10px;
  background: rgba(24, 24, 28, 0.94);
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.35);
}

.tool-group {
  display: flex;
  align-items: center;
  gap: 4px;
}

.divider {
  width: 1px;
  height: 20px;
  background: rgba(255, 255, 255, 0.16);
}

.tool-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  padding: 0;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: rgba(255, 255, 255, 0.82);
  cursor: pointer;
}

.tool-btn:hover {
  background: rgba(255, 255, 255, 0.14);
}

.tool-btn.active {
  background: #3b82f6;
  color: #fff;
}

.tool-btn:disabled {
  opacity: 0.35;
  cursor: default;
  background: transparent;
}

.icon {
  width: 16px;
  height: 16px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.4;
  stroke-linecap: round;
  stroke-linejoin: round;
}

.color-btn {
  width: 18px;
  height: 18px;
  padding: 0;
  border: 2px solid rgba(255, 255, 255, 0.25);
  border-radius: 50%;
  cursor: pointer;
}

.color-btn.active {
  border-color: #ffffff;
  box-shadow: 0 0 0 2px rgba(59, 130, 246, 0.9);
}

.btn {
  height: 28px;
  padding: 0 14px;
  border: none;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.12);
  color: #fff;
  font-size: 13px;
  cursor: pointer;
}

.btn:hover {
  background: rgba(255, 255, 255, 0.2);
}

.btn.primary {
  background: #3b82f6;
}

.btn.primary:hover {
  background: #2f74e0;
}

.btn:disabled {
  opacity: 0.6;
  cursor: default;
}

.capture-error {
  position: absolute;
  left: 50%;
  top: 50%;
  transform: translate(-50%, -50%);
  width: min(420px, 80vw);
  padding: 24px;
  border-radius: 14px;
  background: #1c1c22;
  color: #fff;
  text-align: center;
  cursor: default;
}

.capture-error-title {
  font-size: 17px;
  font-weight: 600;
}

.capture-error-desc {
  margin-top: 10px;
  font-size: 13px;
  line-height: 20px;
  color: rgba(255, 255, 255, 0.72);
}

.capture-error-actions {
  margin-top: 18px;
  display: flex;
  gap: 10px;
  justify-content: center;
}

.capture-error-hint {
  margin-top: 14px;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.45);
}
</style>
