use std::collections::hash_map::DefaultHasher;
use std::fs::OpenOptions;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arboard::Clipboard;
use tauri::{AppHandle, Emitter};

#[cfg(not(target_os = "windows"))]
use tokio::time::sleep;

#[cfg(target_os = "windows")]
use windows::core::w;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
#[cfg(target_os = "windows")]
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, RegisterClassW,
    TranslateMessage, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE, WNDCLASSW,
};

use crate::{
    classify,
    models::{encode_png_data, NewClipboardItem},
    sdk::ClipboardSdk,
};

struct CapturedItem {
    item: NewClipboardItem,
    hash: u64,
}

/// 短暂抑制 Xpaste 自身写剪贴板导致的回环重录（例如粘贴多文件/HTML/图片或复制同步码）。
struct SelfWriteSuppression {
    /// 抑制精确哈希（普通自粘贴），2 秒内命中即跳过重录
    expected_hash: Option<u64>,
    /// 抑制任意下一次捕获（复制敏感同步码），2 秒内命中一次即消耗
    suppress_next_secret: bool,
    expires_at: Instant,
}

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static SELF_WRITE: OnceLock<Mutex<Option<SelfWriteSuppression>>> = OnceLock::new();

/// 日志单文件上限 2 MB，超过自动轮转为 `.log.old`，避免长期运行无限膨胀。
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// 原始 RGBA 上限提升到 64 MB（兼容 4K 33MB / MacBook Pro Retina 24MB 截图）；
/// 入库前会等比压到最长边 3840px 并编码为 PNG。
const MAX_RAW_IMAGE_SIZE: usize = 64 * 1024 * 1024;
const MAX_STORED_IMAGE_DIMENSION: u32 = 3840;

pub fn init_logger(path: PathBuf) {
    let _ = LOG_PATH.set(path.clone());
    log_line(&format!("logger initialized: {}", path.display()));
}

/// 标记 Xpaste 刚刚向系统剪贴板写入了某段文本，短时间内忽略监听器回环捕获。
pub fn suppress_self_write_text(text: &str) {
    let hash = hash_text(text);
    set_suppression(SelfWriteSuppression {
        expected_hash: Some(hash),
        suppress_next_secret: false,
        expires_at: Instant::now() + Duration::from_secs(2),
    });
}

/// 标记 Xpaste 刚刚向系统剪贴板写入了图片，短时间内忽略监听器回环捕获。
pub fn suppress_self_write_image(bytes: &[u8], width: usize, height: usize) {
    let hash = hash_image(bytes, width, height);
    set_suppression(SelfWriteSuppression {
        expected_hash: Some(hash),
        suppress_next_secret: false,
        expires_at: Instant::now() + Duration::from_secs(2),
    });
}

/// 抑制下一次敏感复制（例如复制多设备同步码），避免私密口令落入历史库并被同步出去。
pub fn suppress_next_secret_copy() {
    set_suppression(SelfWriteSuppression {
        expected_hash: None,
        suppress_next_secret: true,
        expires_at: Instant::now() + Duration::from_secs(3),
    });
}

fn set_suppression(entry: SelfWriteSuppression) {
    let slot = SELF_WRITE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(entry);
    }
}

fn should_suppress(hash: u64) -> bool {
    let Some(slot) = SELF_WRITE.get() else {
        return false;
    };
    let Ok(mut guard) = slot.lock() else {
        return false;
    };
    let Some(entry) = guard.as_ref() else {
        return false;
    };
    if Instant::now() > entry.expires_at {
        *guard = None;
        return false;
    }
    if entry.suppress_next_secret || entry.expected_hash == Some(hash) {
        *guard = None;
        return true;
    }
    false
}

pub fn start_watcher(app_handle: AppHandle, sdk: ClipboardSdk) {
    #[cfg(target_os = "windows")]
    {
        log_line("clipboard: starting Windows listener thread");
        std::thread::spawn(move || {
            let handle = app_handle.clone();
            if let Err(err) = run_clipboard_listener(handle.clone(), sdk.clone()) {
                log_line(&format!("clipboard listener failed: {err}"));
                start_polling_windows(handle, sdk);
            }
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        start_polling_async(app_handle, sdk);
    }
}

#[cfg(target_os = "windows")]
fn start_polling_windows(app_handle: AppHandle, sdk: ClipboardSdk) {
    std::thread::spawn(move || {
        let _com = ComGuard::init();
        log_line("clipboard: fallback polling started");
        let mut last_seq = unsafe { GetClipboardSequenceNumber() };
        let mut last_hash: Option<u64> = None;
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let seq = unsafe { GetClipboardSequenceNumber() };
            if seq == last_seq {
                continue;
            }
            last_seq = seq;
            if let Some(captured) = capture_clipboard_with_retry(last_hash) {
                handle_captured(&mut last_hash, &app_handle, &sdk, captured, true);
            }
        }
    });
}

#[cfg(not(target_os = "windows"))]
fn start_polling_async(app_handle: AppHandle, sdk: ClipboardSdk) {
    tauri::async_runtime::spawn(async move {
        let mut last_hash: Option<u64> = None;
        #[cfg(target_os = "macos")]
        let mut last_change_count = crate::macos::pasteboard_change_count();

        loop {
            sleep(Duration::from_millis(500)).await;

            // macOS 先读一次廉价的 NSPasteboard.changeCount 整数；未变化时完全不读图也不编码，
            // 避免剪贴板停着一张截图时每 0.5 秒重复压一遍 PNG 烧爆 CPU。
            #[cfg(target_os = "macos")]
            {
                let current = crate::macos::pasteboard_change_count();
                if current.is_some() && current == last_change_count {
                    continue;
                }
                last_change_count = current;
            }

            let prev_hash = last_hash;
            // 把剪贴板读取与 PNG 编码移到阻塞线程池，避免拖垮 Tokio worker
            let captured =
                tokio::task::spawn_blocking(move || capture_clipboard(prev_hash))
                    .await
                    .ok()
                    .flatten();
            if let Some(captured) = captured {
                handle_captured(&mut last_hash, &app_handle, &sdk, captured, true);
            }
        }
    });
}

fn handle_captured(
    last_hash: &mut Option<u64>,
    app_handle: &AppHandle,
    sdk: &ClipboardSdk,
    captured: CapturedItem,
    skip_unchanged: bool,
) {
    if should_suppress(captured.hash) {
        *last_hash = Some(captured.hash);
        log_line("clipboard: suppressed self-write capture");
        return;
    }
    if skip_unchanged && *last_hash == Some(captured.hash) {
        return;
    }
    *last_hash = Some(captured.hash);
    log_line(&format!(
        "clipboard: captured item hash={} format={} category={}",
        captured.hash, captured.item.format, captured.item.category
    ));
    let sdk = sdk.clone();
    let handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        match sdk.save_if_new(captured.item).await {
            Ok(false) => log_line("clipboard: duplicate content, copy count incremented"),
            Err(err) => {
                log_line(&format!("failed to insert clipboard item: {err}"));
                return;
            }
            Ok(true) => log_line("clipboard: new content inserted"),
        }
        if let Err(err) = handle.emit("clipboard://updated", ()) {
            log_line(&format!("clipboard: event emit failed: {err}"));
        }
    });
}

#[cfg(target_os = "windows")]
const CF_HDROP: u32 = 15;

/// RAII 封装 OpenClipboard / CloseClipboard：只有打开成功时才关闭，
/// 避免打开失败时误关同进程其它线程正在使用的剪贴板句柄。
#[cfg(target_os = "windows")]
struct ClipboardGuard;

#[cfg(target_os = "windows")]
impl ClipboardGuard {
    fn open() -> Option<Self> {
        use windows::Win32::System::DataExchange::OpenClipboard;
        unsafe { OpenClipboard(HWND(std::ptr::null_mut())).ok().map(|_| Self) }
    }
}

#[cfg(target_os = "windows")]
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        use windows::Win32::System::DataExchange::CloseClipboard;
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

#[cfg(target_os = "windows")]
struct ComGuard(bool);

#[cfg(target_os = "windows")]
impl ComGuard {
    fn init() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self(ok)
    }
}

#[cfg(target_os = "windows")]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// 读取剪贴板里的文件/文件夹路径列表（CF_HDROP）。
#[cfg(target_os = "windows")]
fn read_clipboard_file_paths() -> Option<Vec<String>> {
    use windows::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    let _guard = ClipboardGuard::open()?;
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP).is_err() {
            return None;
        }
        match GetClipboardData(CF_HDROP) {
            Ok(handle) => {
                let drop = HDROP(handle.0);
                let count = DragQueryFileW(drop, u32::MAX, None);
                let mut result = Vec::with_capacity(count as usize);
                for index in 0..count {
                    let required = DragQueryFileW(drop, index, None) as usize;
                    if required == 0 {
                        continue;
                    }
                    let mut buffer = vec![0u16; required + 1];
                    let copied = DragQueryFileW(drop, index, Some(&mut buffer[..])) as usize;
                    if copied == 0 {
                        continue;
                    }
                    result.push(String::from_utf16_lossy(&buffer[..copied]));
                }
                Some(result)
            }
            Err(err) => {
                log_line(&format!("clipboard: GetClipboardData(CF_HDROP) failed: {err}"));
                None
            }
        }
    }
}

/// 把文件/文件夹路径封装成一条历史记录：粘贴时写回的就是完整路径。
fn build_file_capture(paths: Vec<String>) -> Option<CapturedItem> {
    let normalized: Vec<String> = paths
        .into_iter()
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
        .collect();
    if normalized.is_empty() {
        return None;
    }

    // 跳过 UNC 路径的 is_dir()，防止触发远程 SMB 阻塞
    let is_folder = normalized
        .iter()
        .all(|path| !classify::is_unc_path(path) && Path::new(path).is_dir());
    let sep = if cfg!(target_os = "windows") {
        "\r\n"
    } else {
        "\n"
    };
    let joined = normalized.join(sep);
    let hash = hash_text(&joined);

    let item = NewClipboardItem {
        format: "file".to_string(),
        category: if is_folder { "folder" } else { "file" }.to_string(),
        text: Some(joined),
        html: None,
        file_path: Some(normalized[0].clone()),
        color: None,
        image: None,
        image_width: None,
        image_height: None,
        created_at: now_ms(),
    };
    Some(CapturedItem { item, hash })
}

fn capture_clipboard(skip_if_hash: Option<u64>) -> Option<CapturedItem> {
    // Windows 下优先识别文件/文件夹复制（CF_HDROP）
    #[cfg(target_os = "windows")]
    if let Some(paths) = read_clipboard_file_paths() {
        if let Some(captured) = build_file_capture(paths) {
            return Some(captured);
        }
    }

    let mut clipboard = match Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(err) => {
            log_line(&format!("clipboard init failed: {err}"));
            return None;
        }
    };

    // macOS 访达复制文件时同时写入 public.file-url 与纯文本文件名，
    // 必须优先于 get_text() 检查 file_list()，否则只能录到文件名而丢路径。
    #[cfg(target_os = "macos")]
    if let Ok(paths) = clipboard.get().file_list() {
        if !paths.is_empty() {
            let paths: Vec<String> = paths
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            if let Some(captured) = build_file_capture(paths) {
                return Some(captured);
            }
        }
    }

    if let Ok(image) = clipboard.get_image() {
        let bytes = image.bytes.into_owned();
        if bytes.len() > MAX_RAW_IMAGE_SIZE {
            log_line(&format!(
                "clipboard: image too large ({} bytes), skipping",
                bytes.len()
            ));
            return None;
        }
        let hash = hash_image(&bytes, image.width, image.height);
        // 在昂贵的 PNG 编码之前先做去重检查
        if skip_if_hash == Some(hash) {
            return None;
        }
        let max_dim = (image.width > MAX_STORED_IMAGE_DIMENSION as usize
            || image.height > MAX_STORED_IMAGE_DIMENSION as usize)
            .then_some(MAX_STORED_IMAGE_DIMENSION);
        let Some((png, width, height)) =
            encode_png_data(bytes, image.width as i64, image.height as i64, max_dim)
        else {
            log_line("clipboard: image encode failed, skipping");
            return None;
        };
        let item = NewClipboardItem {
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
        };
        return Some(CapturedItem { item, hash });
    }

    if let Ok(text) = clipboard.get_text() {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        // 保留原始缩进与换行（不破坏复制的 Python/YAML 代码），仅用 trimmed 做分类识别
        let hash = hash_text(&text);
        if skip_if_hash == Some(hash) {
            return None;
        }
        let classification = classify::classify_text(trimmed);
        let item = NewClipboardItem {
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
        };
        return Some(CapturedItem { item, hash });
    }

    None
}

#[cfg(target_os = "windows")]
fn capture_clipboard_with_retry(skip_if_hash: Option<u64>) -> Option<CapturedItem> {
    for attempt in 0..5 {
        if let Some(captured) = capture_clipboard(skip_if_hash) {
            return Some(captured);
        }
        if attempt < 4 {
            std::thread::sleep(Duration::from_millis(60));
        }
    }
    None
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn hash_image(bytes: &[u8], width: usize, height: usize) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    width.hash(&mut hasher);
    height.hash(&mut hasher);
    hasher.finish()
}

#[cfg(target_os = "windows")]
fn run_clipboard_listener(app_handle: AppHandle, sdk: ClipboardSdk) -> windows::core::Result<()> {
    let _com = ComGuard::init();
    log_line("clipboard: listener thread initialized");

    let class_name = w!("PasteAppClipboardListener");
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let wnd_class = WNDCLASSW {
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        lpfnWndProc: Some(window_proc),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wnd_class);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            class_name,
            w!(""),
            Default::default(),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinstance,
            None,
        )?
    };
    log_line("clipboard: message-only window created");

    if let Err(err) = unsafe { AddClipboardFormatListener(hwnd) } {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err(err);
    }
    log_line("clipboard: AddClipboardFormatListener ok");

    let mut msg = MSG::default();
    let mut last_hash: Option<u64> = None;
    loop {
        let result = unsafe { GetMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0) };
        if result.0 <= 0 {
            break;
        }
        if msg.message == WM_CLIPBOARDUPDATE {
            log_line("clipboard: WM_CLIPBOARDUPDATE received");
            if let Some(captured) = capture_clipboard_with_retry(None) {
                handle_captured(&mut last_hash, &app_handle, &sdk, captured, false);
            } else {
                log_line("clipboard update received but no data captured");
            }
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
        let _ = DestroyWindow(hwnd);
    }
    log_line("clipboard: listener thread exiting");

    Ok(())
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub(crate) fn log_line(message: &str) {
    if let Some(path) = LOG_PATH.get() {
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.len() > MAX_LOG_BYTES {
                let old_path = path.with_extension("log.old");
                let _ = std::fs::remove_file(&old_path);
                let _ = std::fs::rename(path, &old_path);
            }
        }
        let line = format!("{} {}\n", now_ms(), message);
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}
