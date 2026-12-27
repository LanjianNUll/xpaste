use std::borrow::Cow;
use std::io::Cursor;
use std::time::{SystemTime, UNIX_EPOCH};

use arboard::ImageData;
use base64::Engine;
use sqlx::SqlitePool;

use crate::history_repository::HistoryFilter;
use crate::models::{
    decode_image_blob, decode_sync_image, encode_png, encode_png_data, is_png_blob, ClipboardItem,
    ClipboardItemRow, HistoryPage, HistoryPageQuery, NewClipboardItem, SyncExportItem,
    SyncImportItem,
};
use crate::{classify, clipboard, db, history_repository};

const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 200;
const MAX_BASE64_IMAGE_BYTES: usize = 30 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STORED_DIMENSION: u32 = 3840;
// 收藏是用户精选的集合，主面板要能一页看全，默认限额比历史更宽。
const FAVORITE_DEFAULT_LIMIT: i64 = 200;
const FAVORITE_MAX_LIMIT: i64 = 1000;
/// 单次同步最多搬运的记录条数，控制单个请求的体积。
const SYNC_BATCH: i64 = 200;
/// 单条同步记录允许的最大文本体积，超过直接丢弃而不是截断（截断会悄悄改内容）。
const SYNC_MAX_TEXT_BYTES: usize = 512 * 1024;

/// 条目数据来源：历史记录或收藏快照，决定按哪个表读写完整内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemSource {
    History,
    Favorite,
}

impl ItemSource {
    /// 前端命令参数解析：未传或无法识别时回落到历史记录。
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("favorite") => ItemSource::Favorite,
            _ => ItemSource::History,
        }
    }
}

/// 与 UI 无关的剪贴板 SDK，统一提供历史存储、查询、删除和写回能力。
#[derive(Clone)]
pub struct ClipboardSdk {
    pool: SqlitePool,
}

impl ClipboardSdk {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn list_history(
        &self,
        query: &str,
        limit: Option<i64>,
    ) -> Result<Vec<ClipboardItem>, String> {
        let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let rows = if query.trim().is_empty() {
            db::list_items(&self.pool, limit).await
        } else {
            db::search_items(&self.pool, query.trim(), limit).await
        }
        .map_err(database_error)?;

        Ok(rows.into_iter().map(ClipboardItem::from_summary).collect())
    }

    pub async fn list_history_by_date(
        &self,
        query: &str,
        start_ts: i64,
        end_ts: i64,
        limit: Option<i64>,
    ) -> Result<Vec<ClipboardItem>, String> {
        let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let rows = if query.trim().is_empty() {
            db::list_items_by_date_range(&self.pool, start_ts, end_ts, limit).await
        } else {
            db::search_items_by_date_range(&self.pool, query.trim(), start_ts, end_ts, limit).await
        }
        .map_err(database_error)?;

        Ok(rows.into_iter().map(ClipboardItem::from_summary).collect())
    }

    pub async fn history_page(&self, query: HistoryPageQuery) -> Result<HistoryPage, String> {
        let page_size = query.page_size.clamp(1, 100);
        let page = query.page.max(1);
        let offset = (page - 1).saturating_mul(page_size);
        let filter = HistoryFilter {
            start_ts: query.start_ts,
            end_ts: query.end_ts,
            keyword: &query.keyword,
            formats: &query.formats,
            categories: &query.categories,
        };
        let rows = history_repository::query_page(&self.pool, &filter, page_size, offset)
            .await
            .map_err(database_error)?;
        let total = history_repository::count(&self.pool, &filter)
            .await
            .map_err(database_error)?;
        Ok(HistoryPage {
            items: rows.into_iter().map(ClipboardItem::from_summary).collect(),
            total,
        })
    }

    pub async fn save_text(&self, text: String) -> Result<(), String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("文本内容不能为空".to_string());
        }
        let classification = classify::classify_text(trimmed);
        // 保留原始缩进与换行，不丢失代码片段前导空格
        self.save_if_new(NewClipboardItem {
            format: classification.format,
            category: classification.category,
            text: Some(text),
            html: None,
            file_path: classification.file_path,
            color: classification.color,
            image: None,
            image_width: None,
            image_height: None,
            created_at: now_ms(),
        })
        .await
        .map(|_| ())
    }

    pub async fn save_png_base64(&self, image_base64: String) -> Result<(), String> {
        let (png, width, height) = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, i64, i64), String> {
            let encoded = image_base64
                .split_once(',')
                .map(|(_, data)| data)
                .unwrap_or(&image_base64)
                .trim();
            if encoded.is_empty() {
                return Err("图片数据不能为空".to_string());
            }
            if encoded.len() > MAX_BASE64_IMAGE_BYTES {
                return Err("图片数据超过大小限制".to_string());
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| "图片 Base64 数据无效".to_string())?;
            if bytes.len() > MAX_IMAGE_BYTES {
                return Err("图片超过 20MB 限制".to_string());
            }
            let mut reader = image::ImageReader::new(Cursor::new(&bytes))
                .with_guessed_format()
                .map_err(|_| "图片格式不受支持".to_string())?;
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(8192);
            limits.max_image_height = Some(8192);
            limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
            reader.limits(limits);
            let rgba = reader
                .decode()
                .map_err(|_| "图片解码失败或占用内存过大".to_string())?
                .to_rgba8();
            let (w, h) = rgba.dimensions();
            // 非 PNG（如 JPEG/WebP/GIF）或超 3840px 时统一转码为合法 PNG，避免后续误当成旧 RGBA 擦除
            if is_png_blob(&bytes) && w <= MAX_STORED_DIMENSION && h <= MAX_STORED_DIMENSION {
                Ok((bytes, i64::from(w), i64::from(h)))
            } else {
                let max_dim = (w > MAX_STORED_DIMENSION || h > MAX_STORED_DIMENSION)
                    .then_some(MAX_STORED_DIMENSION);
                encode_png_data(rgba.into_raw(), i64::from(w), i64::from(h), max_dim)
                    .ok_or_else(|| "图片转码 PNG 失败".to_string())
            }
        })
        .await
        .map_err(|err| format!("图片处理线程异常：{err}"))??;

        self.save_if_new(NewClipboardItem {
            format: "image".to_string(),
            category: "image".to_string(),
            text: None,
            html: None,
            file_path: None,
            color: None,
            image: Some(png),
            image_width: Some(width),
            image_height: Some(height),
            created_at: now_ms(),
        })
        .await
        .map(|_| ())
    }

    pub async fn save_if_new(&self, item: NewClipboardItem) -> Result<bool, String> {
        let is_image = item.format == "image";
        let saved = db::insert_or_increment_item(&self.pool, item)
            .await
            .map_err(database_error)?;
        if is_image {
            // 图片很占空间：每次新增后检查预算，超了就从最老的图片开始删
            if let Err(error) = db::enforce_image_budget(&self.pool).await {
                // 清理失败不影响这次保存
                eprintln!("image budget cleanup failed: {error}");
            }
        }
        Ok(saved)
    }

    pub async fn image_base64(
        &self,
        source: ItemSource,
        id: i64,
        thumbnail: bool,
    ) -> Result<String, String> {
        let row = self.get_row(source, id).await?;
        if row.format != "image" {
            return Err("该记录不是图片".to_string());
        }
        let bytes = row.image.ok_or_else(|| "图片数据损坏".to_string())?;
        let width = row.image_width;
        let height = row.image_height;
        let max_dimension = thumbnail.then_some(240);
        tokio::task::spawn_blocking(move || encode_png(bytes, width, height, max_dimension))
            .await
            .map_err(|err| format!("图片编码线程异常：{err}"))?
            .ok_or_else(|| "图片数据损坏".to_string())
    }

    pub async fn copy_item(&self, source: ItemSource, id: i64) -> Result<(), String> {
        let row = self.get_row(source, id).await?;
        tokio::task::spawn_blocking(move || write_to_clipboard(row))
            .await
            .map_err(|err| format!("写入剪贴板线程异常：{err}"))?
    }

    /// 取一条记录的完整文本，供编辑器插入素材使用。
    ///
    /// 列表查询为了控制传输量会把 text/html 截到 4096 字符（见 db.rs 的
    /// `substr(text, 1, 4096)`）。编辑器是唯一需要原文的地方，因此这里按 id
    /// 重新读整行，避免把长文静默插成半截。
    pub async fn item_text(&self, source: ItemSource, id: i64) -> Result<String, String> {
        let row = self.get_row(source, id).await?;
        Ok(row
            .text
            .or(row.html)
            .or(row.file_path)
            .or(row.color)
            .unwrap_or_default())
    }

    /// 收藏切换：单事务原子操作，保留原 copy_count 与 source_device。
    pub async fn toggle_favorite(&self, id: i64) -> Result<bool, String> {
        db::toggle_favorite_tx(&self.pool, id, now_ms())
            .await
            .map_err(database_error)?
            .ok_or_else(|| "记录不存在".to_string())
    }

    pub async fn remove_favorite(&self, id: i64) -> Result<(), String> {
        db::delete_favorite(&self.pool, id)
            .await
            .map_err(database_error)
    }

    pub async fn list_favorites(
        &self,
        query: &str,
        format: Option<String>,
        limit: Option<i64>,
    ) -> Result<Vec<ClipboardItem>, String> {
        let limit = limit
            .unwrap_or(FAVORITE_DEFAULT_LIMIT)
            .clamp(1, FAVORITE_MAX_LIMIT);
        let format = format.filter(|value| !value.trim().is_empty());
        let rows = if query.trim().is_empty() {
            db::list_favorites(&self.pool, format.as_deref(), limit).await
        } else {
            db::search_favorites(&self.pool, query.trim(), format.as_deref(), limit).await
        }
        .map_err(database_error)?;

        Ok(rows.into_iter().map(ClipboardItem::from_favorite).collect())
    }

    pub async fn clear_history(&self) -> Result<(), String> {
        db::clear_all(&self.pool).await.map_err(database_error)
    }

    pub async fn delete_item(&self, id: i64) -> Result<(), String> {
        db::delete_item(&self.pool, id)
            .await
            .map_err(database_error)
    }

    pub async fn delete_items(&self, ids: &[i64]) -> Result<u64, String> {
        db::delete_items(&self.pool, ids)
            .await
            .map_err(database_error)
    }

    pub async fn delete_by_format(&self, format: &str) -> Result<u64, String> {
        db::delete_items_by_format(&self.pool, format)
            .await
            .map_err(database_error)
    }

    pub async fn delete_by_category(&self, category: &str) -> Result<u64, String> {
        db::delete_items_by_category(&self.pool, category)
            .await
            .map_err(database_error)
    }

    pub async fn delete_by_date(&self, start_ts: i64, end_ts: i64) -> Result<u64, String> {
        db::delete_items_by_date_range(&self.pool, start_ts, end_ts)
            .await
            .map_err(database_error)
    }

    pub async fn format_stats(&self) -> Result<Vec<(String, i64)>, String> {
        db::count_items_by_format(&self.pool)
            .await
            .map_err(database_error)
    }

    pub async fn category_stats(&self) -> Result<Vec<(String, i64)>, String> {
        db::count_items_by_category(&self.pool)
            .await
            .map_err(database_error)
    }

    /// 多设备同步：取出 `(since_ts, since_id)` 之后本机新增的记录（时间正序）。
    pub async fn sync_export(
        &self,
        since_ts: i64,
        since_id: Option<i64>,
        limit: Option<i64>,
        include_images: bool,
    ) -> Result<Vec<SyncExportItem>, String> {
        let limit = limit.unwrap_or(SYNC_BATCH).clamp(1, SYNC_BATCH);
        db::sync_export_items(
            &self.pool,
            since_ts,
            since_id.unwrap_or(0),
            limit,
            include_images,
        )
        .await
        .map_err(database_error)
    }

    /// 多设备同步：把对端记录写进本地库，返回真正新增的条数。
    pub async fn sync_import(&self, items: Vec<SyncImportItem>) -> Result<u64, String> {
        let mut inserted = 0_u64;
        let mut images_inserted = false;
        for raw in items {
            let Some(item) = sanitize_import(raw) else {
                continue;
            };
            let is_image = item.format == "image";
            // 图片在这里校验 PNG 并取出尺寸；解不开就当这条记录损坏，跳过而不是整轮失败
            let image = if item.format == "image" {
                match item.image.as_deref().and_then(decode_sync_image) {
                    Some(decoded) => Some(decoded),
                    None => continue,
                }
            } else {
                None
            };
            if db::sync_insert_remote(&self.pool, &item, image)
                .await
                .map_err(database_error)?
            {
                inserted += 1;
                if is_image {
                    images_inserted = true;
                }
            }
        }
        if images_inserted {
            // 同步进来的图片同样纳入预算，避免另一端把本机撑满
            if let Err(error) = db::enforce_image_budget(&self.pool).await {
                eprintln!("image budget cleanup failed after sync: {error}");
            }
        }
        Ok(inserted)
    }

    async fn get_row(&self, source: ItemSource, id: i64) -> Result<ClipboardItemRow, String> {        match source {
            ItemSource::History => db::get_item(&self.pool, id).await,
            ItemSource::Favorite => db::get_favorite_row(&self.pool, id).await,
        }
        .map_err(database_error)?
        .ok_or_else(|| "记录不存在".to_string())
    }
}

fn write_to_clipboard(row: ClipboardItemRow) -> Result<(), String> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|err| format!("打开剪贴板失败：{err}"))?;
    match row.format.as_str() {
        "image" => {
            let bytes = row.image.ok_or_else(|| "图片数据损坏".to_string())?;
            let (rgba, width, height) = decode_image_blob(bytes, row.image_width, row.image_height)
                .ok_or_else(|| "图片数据损坏".to_string())?;
            clipboard::suppress_self_write_image(&rgba, width as usize, height as usize);
            clipboard
                .set_image(ImageData {
                    width: width as usize,
                    height: height as usize,
                    bytes: Cow::Owned(rgba),
                })
                .map_err(|err| format!("写入剪贴板失败：{err}"))?;
        }
        "html" => {
            let html = row.html.ok_or_else(|| "HTML 内容为空".to_string())?;
            if let Some(ref alt) = row.text {
                clipboard::suppress_self_write_text(alt);
            }
            clipboard
                .set_html(html, row.text)
                .map_err(|err| format!("写入剪贴板失败：{err}"))?;
        }
        "file" => {
            let text = row
                .text
                .or(row.file_path)
                .ok_or_else(|| "文件路径为空".to_string())?;
            clipboard::suppress_self_write_text(&text);
            clipboard
                .set_text(text)
                .map_err(|err| format!("写入剪贴板失败：{err}"))?;
        }
        _ => {
            let text = row
                .text
                .or(row.file_path)
                .or(row.color)
                .ok_or_else(|| "记录内容为空".to_string())?;
            clipboard::suppress_self_write_text(&text);
            clipboard
                .set_text(text)
                .map_err(|err| format!("写入剪贴板失败：{err}"))?;
        }
    }
    Ok(())
}

fn database_error(error: sqlx::Error) -> String {
    format!("数据库操作失败：{error}")
}
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 同步入库前的净化。
///
/// 记录虽然是从加密房间里解出来的，但内容仍然来自"另一台设备"，而房间是
/// 凭同步码共享的——这个边界一律按不可信输入处理：长度封顶、格式收敛、
/// 时间戳修正、空记录丢弃。宁可少同步一条，也不能让脏数据把界面撑爆。
fn sanitize_import(mut item: SyncImportItem) -> Option<SyncImportItem> {
    item.format = item.format.trim().to_ascii_lowercase();
    item.category = item.category.trim().to_ascii_lowercase();

    // 图片必须带 PNG Base64；其它字段一律清空，避免写出"有格式没内容"的空记录。
    if item.format == "image" || item.category == "image" {
        if item.image.as_deref().map(str::trim).unwrap_or("").is_empty() {
            return None;
        }
        item.format = "image".to_string();
        item.category = "image".to_string();
        item.text = None;
        item.html = None;
        item.color = None;
        item.file_path = None;
    } else {
        item.image = None;
        if !matches!(item.format.as_str(), "text" | "html" | "file" | "color") {
            item.format = "text".to_string();
        }
        if !matches!(item.category.as_str(), "text" | "link" | "file" | "folder") {
            item.category = if item.format == "file" {
                "file".to_string()
            } else {
                "text".to_string()
            };
        }

        let non_empty = |opt: Option<&str>| opt.map(|v| !v.trim().is_empty()).unwrap_or(false);
        let has_content = non_empty(item.text.as_deref())
            || non_empty(item.html.as_deref())
            || non_empty(item.color.as_deref())
            || non_empty(item.file_path.as_deref());
        if !has_content {
            return None;
        }

        let total = [
            item.text.as_ref(),
            item.html.as_ref(),
            item.file_path.as_ref(),
            item.color.as_ref(),
        ]
        .into_iter()
        .flatten()
        .map(String::len)
        .sum::<usize>();
        if total > SYNC_MAX_TEXT_BYTES {
            return None;
        }
    }

    // 对端时钟可能不准：未来时间会让记录一直钉在列表顶部，归零则永远排在末尾。
    let now = now_ms();
    if item.created_at <= 0 || item.created_at > now + 86_400_000 {
        item.created_at = now;
    }

    Some(item)
}
