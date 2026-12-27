import { ElMessage } from "element-plus";
import type { ClipboardItem, DateRange, DateRangeType, ItemSource } from "@/types";
import { getClipboardImage } from "@/services/api";
import { openImageViewer } from "@/services/imageViewer";

export const categoryLabel: Record<ClipboardItem["category"], string> = {
  link: "链接",
  image: "图片",
  text: "文本",
  file: "文件",
  folder: "文件夹"
};

export const formatLabel: Record<ClipboardItem["format"], string> = {
  text: "文本",
  image: "图片",
  html: "HTML",
  file: "文件",
  color: "颜色"
};

export interface HighlightSegment {
  text: string;
  match: boolean;
}

/**
 * 将文本按关键词拆成纯文本片段与高亮片段。
 * 不经过 HTML 转义与 v-html，避免搜索 a/amp/lt 等字符时破坏 &amp;/&lt; 实体，也杜绝 XSS 风险。
 */
export function splitHighlightSegments(text: string, keyword: string): HighlightSegment[] {
  const trimmed = keyword.trim();
  if (!text) return [];
  if (!trimmed) return [{ text, match: false }];

  const escaped = trimmed.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const regex = new RegExp(escaped, "gi");
  const segments: HighlightSegment[] = [];
  let lastIndex = 0;
  let match: RegExpExecArray | null;

  while ((match = regex.exec(text)) !== null) {
    if (match[0].length === 0) break;
    if (match.index > lastIndex) {
      segments.push({ text: text.slice(lastIndex, match.index), match: false });
    }
    segments.push({ text: match[0], match: true });
    lastIndex = match.index + match[0].length;
  }

  if (lastIndex < text.length) {
    segments.push({ text: text.slice(lastIndex), match: false });
  }

  return segments;
}

export function filePreview(item: ClipboardItem): string {
  const paths = (item.text ?? item.filePath ?? "")
    .split(/\r?\n/)
    .map((path) => path.trim())
    .filter(Boolean);
  if (paths.length === 0) return "[文件]";
  if (paths.length === 1) return paths[0];
  return `${paths[0]} 等 ${paths.length} 个路径`;
}

export function shortPreview(item: ClipboardItem, maxLength?: number): string {
  if (item.format === "image") return "[图片]";
  if (item.format === "file") return filePreview(item);
  if (item.format === "color") return item.color ?? item.text ?? "[颜色]";
  const text = item.text ?? item.html ?? "";
  if (maxLength && text.length > maxLength) {
    return `${text.slice(0, maxLength)}...`;
  }
  return text;
}

export function itemTypeLabel(item: ClipboardItem): string {
  if (item.category === "folder") return "文件夹";
  return `${categoryLabel[item.category] ?? item.category} / ${formatLabel[item.format] ?? item.format}`;
}

export function formatClock(ts: number): string {
  const date = new Date(ts);
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

export function formatDateTime(ts: number): string {
  const date = new Date(ts);
  return `${date.getMonth() + 1}/${date.getDate()} ${formatClock(ts)}`;
}

/** 当天显示时分，昨天显示「昨天 HH:MM」，同年显示日期，跨年带年份。 */
export function formatSmartTime(ts: number): string {
  const date = new Date(ts);
  const now = new Date();
  const clock = formatClock(ts);
  if (date.toDateString() === now.toDateString()) return clock;
  const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
  if (date.toDateString() === yesterday.toDateString()) return `昨天 ${clock}`;
  if (date.getFullYear() === now.getFullYear()) {
    return `${date.getMonth() + 1}月${date.getDate()}日`;
  }
  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()}`;
}

/** 按自然日起止构造毫秒时间戳，规避夏令时 23h/25h 天偏移。 */
export function dayRangeOf(year: number, month: number, day: number): DateRange {
  const start = new Date(year, month, day, 0, 0, 0, 0);
  const nextDay = new Date(year, month, day + 1, 0, 0, 0, 0);
  return {
    startTs: start.getTime(),
    endTs: nextDay.getTime() - 1
  };
}

export function getSingleDateRange(type: DateRangeType, customDate?: Date | null): DateRange {
  const now = new Date();
  const y = now.getFullYear();
  const m = now.getMonth();
  const d = now.getDate();

  switch (type) {
    case "yesterday":
      return dayRangeOf(y, m, d - 1);
    case "beforeYesterday":
      return dayRangeOf(y, m, d - 2);
    case "custom": {
      const target = customDate instanceof Date && !Number.isNaN(customDate.getTime()) ? customDate : now;
      return dayRangeOf(target.getFullYear(), target.getMonth(), target.getDate());
    }
    case "today":
    default:
      return dayRangeOf(y, m, d);
  }
}

export function getFilterDateRange(
  type: DateRangeType,
  customRange?: [Date, Date] | null
): DateRange | null {
  if (type === "all") return null;
  if (type === "customRange") {
    const now = new Date();
    if (
      Array.isArray(customRange) &&
      customRange.length === 2 &&
      customRange[0] instanceof Date &&
      customRange[1] instanceof Date &&
      !Number.isNaN(customRange[0].getTime()) &&
      !Number.isNaN(customRange[1].getTime())
    ) {
      const [start, end] = customRange;
      const startDate = new Date(start.getFullYear(), start.getMonth(), start.getDate(), 0, 0, 0, 0);
      const endNextDay = new Date(end.getFullYear(), end.getMonth(), end.getDate() + 1, 0, 0, 0, 0);
      return {
        startTs: startDate.getTime(),
        endTs: endNextDay.getTime() - 1
      };
    }
    return dayRangeOf(now.getFullYear(), now.getMonth(), now.getDate());
  }
  return getSingleDateRange(type);
}

/** 仅允许 http/https URL 通过系统 shell 打开，防止 file:// 或自定义协议执行风险。 */
export function normalizeSafeHttpUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed || /[\r\n\0]/.test(trimmed)) return null;
  const candidate = /^www\./i.test(trimmed) ? `https://${trimmed}` : trimmed;
  try {
    const parsed = new URL(candidate);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      return parsed.toString();
    }
    return null;
  } catch {
    return null;
  }
}

const SAFE_COLOR_PATTERN =
  /^(?:#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})|(?:rgba?|hsla?)\(\s*[\d.,%\s/]+\s*\))$/;

export function safeCssColor(raw?: string | null): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  return SAFE_COLOR_PATTERN.test(trimmed) ? trimmed : null;
}

/** 按需读取完整原图（thumbnail = false）并打开全局全屏图片预览。 */
export async function previewClipboardImage(
  item: ClipboardItem,
  source?: ItemSource,
  namePrefix = "剪贴板图片"
): Promise<void> {
  try {
    const data = await getClipboardImage(item.id, false, source);
    if (!data) {
      ElMessage.warning("图片已失效或读取失败。");
      return;
    }
    openImageViewer(
      `data:image/png;base64,${data}`,
      `${namePrefix}_${formatClock(item.createdAt).replace(":", "")}`
    );
  } catch {
    ElMessage.error("读取图片失败。");
  }
}
