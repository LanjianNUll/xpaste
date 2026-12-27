//! 截图：冻结鼠标所在显示器的画面 → 前端在冻结帧上选区 → Rust 裁剪并写入系统剪贴板。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use image::RgbaImage;
use tauri::{AppHandle, Manager};

use crate::clipboard::log_line;

pub const CAPTURE_WINDOW: &str = "capture";

/// 一次截图会话里冻结下来的画面。
pub struct CaptureFrame {
    /// 整块显示器的画面，物理像素。使用 Arc 避免编码时整帧 clone 33~59MB。
    image: Arc<RgbaImage>,
    /// Windows：物理像素矩形 `(left, top, width, height)`。
    monitor_physical_rect: Option<(i32, i32, u32, u32)>,
    /// macOS：CoreGraphics 精确逻辑点矩形 `(left, top, width, height)`，避免物理/逻辑坐标混算错屏。
    monitor_logical_rect: Option<(f64, f64, f64, f64)>,
}

static FRAME: OnceLock<Mutex<Option<CaptureFrame>>> = OnceLock::new();
/// 防止快速连按热键触发并发 grab() 把自己的遮罩也截进去。
static STARTING: AtomicBool = AtomicBool::new(false);

fn frame_slot() -> &'static Mutex<Option<CaptureFrame>> {
    FRAME.get_or_init(|| Mutex::new(None))
}

struct StartGuard;
impl Drop for StartGuard {
    fn drop(&mut self) {
        STARTING.store(false, Ordering::SeqCst);
    }
}

/// 唤醒截图：抓屏 → 缓存冻结帧 → 铺满显示器显示浮层。
pub fn start(app: &AppHandle) {
    if is_active(app) {
        cancel(app);
        return;
    }
    if STARTING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _guard = StartGuard;

    match imp::grab() {
        Ok(shot) => {
            log_line(&format!(
                "capture: grabbed {}x{}",
                shot.image.width(),
                shot.image.height()
            ));
            store_frame(CaptureFrame {
                image: Arc::new(shot.image),
                monitor_physical_rect: shot.monitor_physical_rect,
                monitor_logical_rect: shot.monitor_logical_rect,
            });
            show_overlay(app);
            let _ = tauri::Emitter::emit(app, "capture://shown", ());
        }
        Err(message) => {
            log_line(&format!("capture: grab failed: {message}"));
            clear_frame();
            show_overlay(app);
            let _ = tauri::Emitter::emit(app, "capture://failed", message);
        }
    }
}

/// 收起浮层并丢弃冻结帧。
pub fn cancel(app: &AppHandle) {
    clear_frame();
    if let Some(window) = app.get_webview_window(CAPTURE_WINDOW) {
        let _ = window.hide();
    }
}

pub fn is_active(app: &AppHandle) -> bool {
    app.get_webview_window(CAPTURE_WINDOW)
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false)
}

fn store_frame(frame: CaptureFrame) {
    if let Ok(mut slot) = frame_slot().lock() {
        *slot = Some(frame);
    }
}

fn clear_frame() {
    if let Ok(mut slot) = frame_slot().lock() {
        *slot = None;
    }
}

/// 把浮层铺到鼠标所在的那块显示器上。
fn show_overlay(app: &AppHandle) {
    let Some(window) = app.get_webview_window(CAPTURE_WINDOW) else {
        log_line("capture: 截图窗口不存在");
        return;
    };

    let (physical_rect, logical_rect) = frame_slot()
        .lock()
        .ok()
        .map(|slot| {
            slot.as_ref()
                .map(|f| (f.monitor_physical_rect, f.monitor_logical_rect))
                .unwrap_or((None, None))
        })
        .unwrap_or((None, None));

    if let Some((left, top, width, height)) = physical_rect {
        // Windows 混合 DPI 多屏：先定位到目标显示器再设定物理尺寸，
        // 避免跨屏移动时 WM_DPICHANGED 把窗口二次缩放。
        let _ = window.set_position(tauri::PhysicalPosition::new(left, top));
        let _ = window.set_size(tauri::PhysicalSize::new(width, height));
        let _ = window.set_position(tauri::PhysicalPosition::new(left, top));
        let _ = window.set_size(tauri::PhysicalSize::new(width, height));
    } else if let Some((left, top, width, height)) = logical_rect {
        // macOS：直接用被抓显示器的 CGDisplayBounds 逻辑点矩形，
        // 先设尺寸再定位（macOS 改尺寸以左下角为锚点）。
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
        let _ = window.set_position(tauri::LogicalPosition::new(left, top));
    } else if let Some((cursor_x, cursor_y)) = crate::platform::cursor_position() {
        if let Ok(Some(monitor)) = window.monitor_from_point(cursor_x, cursor_y) {
            let scale = positive_scale(monitor.scale_factor());
            let position = monitor.position();
            let size = monitor.size();
            let _ = window.set_size(tauri::LogicalSize::new(
                f64::from(size.width) / scale,
                f64::from(size.height) / scale,
            ));
            let _ = window.set_position(tauri::LogicalPosition::new(
                f64::from(position.x) / scale,
                f64::from(position.y) / scale,
            ));
        }
    }

    let _ = window.show();
    #[cfg(not(target_os = "macos"))]
    let _ = window.set_focus();

    let outer = window.outer_size().ok();
    let position = window.outer_position().ok();
    let scale = window.scale_factor().ok();
    log_line(&format!(
        "capture: overlay shown visible={:?} outer={outer:?} pos={position:?} scale={scale:?}",
        window.is_visible().ok()
    ));
}

fn positive_scale(scale: f64) -> f64 {
    if scale > 0.0 {
        scale
    } else {
        1.0
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FramePayload {
    data_url: String,
    width: u32,
    height: u32,
}

/// 异步读取冻结帧并零拷贝 PNG 编码（移至阻塞线程池，不卡主/IPC 线程）。
#[tauri::command]
pub async fn capture_frame() -> Result<Option<FramePayload>, String> {
    let started = std::time::Instant::now();
    let image = {
        let slot = frame_slot()
            .lock()
            .map_err(|_| "截图状态读取失败".to_string())?;
        slot.as_ref().map(|frame| Arc::clone(&frame.image))
    };

    let Some(image) = image else {
        log_line("capture: frame requested but none stored");
        return Ok(None);
    };

    let width = image.width();
    let height = image.height();
    let (png, data_url) = tokio::task::spawn_blocking(move || -> Result<(usize, String), String> {
        let (png, _, _) = crate::models::encode_rgba_ref_to_png(&image, None)
            .ok_or_else(|| "截图编码失败".to_string())?;
        let png_len = png.len();
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png)
        );
        Ok((png_len, data_url))
    })
    .await
    .map_err(|err| format!("截图编码线程异常：{err}"))??;

    log_line(&format!(
        "capture: frame encoded png={}KB url={}KB in {}ms",
        png / 1024,
        data_url.len() / 1024,
        started.elapsed().as_millis()
    ));

    Ok(Some(FramePayload {
        data_url,
        width,
        height,
    }))
}

#[tauri::command]
pub fn capture_log(message: String) {
    log_line(&format!("capture[ui]: {message}"));
}

/// 确认选区（无标注快路径）：仅在剪贴板写入成功后才清空冻结帧，
/// 避免 Windows 剪贴板短暂被占用导致整张截图直接丢失无法重试。
#[tauri::command]
pub async fn capture_commit(
    app: tauri::AppHandle,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<(), String> {
    let image = {
        let slot = frame_slot()
            .lock()
            .map_err(|_| "截图状态读取失败".to_string())?;
        slot.as_ref()
            .map(|frame| Arc::clone(&frame.image))
            .ok_or_else(|| "没有可用的截图".to_string())?
    };

    let (crop_width, crop_height, left, top) =
        tokio::task::spawn_blocking(move || -> Result<(u32, u32, u32, u32), String> {
            let image_width = image.width();
            let image_height = image.height();
            let left = x.min(image_width.saturating_sub(1));
            let top = y.min(image_height.saturating_sub(1));
            let crop_width = width.min(image_width - left);
            let crop_height = height.min(image_height - top);
            if crop_width == 0 || crop_height == 0 {
                return Err("选区太小".to_string());
            }

            let cropped =
                image::imageops::crop_imm(&*image, left, top, crop_width, crop_height).to_image();
            write_image_to_clipboard(&cropped)?;
            Ok((crop_width, crop_height, left, top))
        })
        .await
        .map_err(|err| format!("裁剪线程异常：{err}"))??;

    clear_frame();
    log_line(&format!(
        "capture: committed {crop_width}x{crop_height} at ({left},{top})"
    ));

    if let Some(window) = app.get_webview_window(CAPTURE_WINDOW) {
        let _ = window.hide();
    }
    Ok(())
}

/// 确认选区（带标注）：限制解码尺寸与内存上限防止 PNG 解压炸弹。
#[tauri::command]
pub async fn capture_commit_image(app: tauri::AppHandle, data_url: String) -> Result<(), String> {
    const MAX_ENCODED_BYTES: usize = 96 * 1024 * 1024;
    const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

    if data_url.len() > MAX_ENCODED_BYTES {
        return Err("截图数据过大".to_string());
    }

    let (width, height) = tokio::task::spawn_blocking(move || -> Result<(u32, u32), String> {
        let encoded = match data_url.split_once(',') {
            Some((_, rest)) => rest,
            None => data_url.as_str(),
        };
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
            .map_err(|error| format!("截图数据解析失败：{error}"))?;

        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|error| format!("截图数据解析失败：{error}"))?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
        reader.limits(limits);

        let image = reader
            .decode()
            .map_err(|error| format!("截图数据解析失败或超出尺寸限制：{error}"))?
            .to_rgba8();

        write_image_to_clipboard(&image)?;
        Ok((image.width(), image.height()))
    })
    .await
    .map_err(|err| format!("标注合成写入线程异常：{err}"))??;

    clear_frame();
    log_line(&format!("capture: committed annotated {width}x{height}"));

    if let Some(window) = app.get_webview_window(CAPTURE_WINDOW) {
        let _ = window.hide();
    }
    Ok(())
}

fn write_image_to_clipboard(image: &RgbaImage) -> Result<(), String> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|error| format!("打开剪贴板失败：{error}"))?;
    clipboard
        .set_image(arboard::ImageData {
            width: image.width() as usize,
            height: image.height() as usize,
            bytes: std::borrow::Cow::Borrowed(image.as_raw()),
        })
        .map_err(|error| format!("写入剪贴板失败：{error}"))
}

#[tauri::command]
pub fn capture_cancel(app: tauri::AppHandle) {
    cancel(&app);
}

#[tauri::command]
pub fn check_screen_recording_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::macos::has_screen_recording_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

#[tauri::command]
pub fn request_screen_recording_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::macos::request_screen_recording_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

#[tauri::command]
pub async fn open_screen_recording_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(crate::macos::open_screen_recording_settings)
            .await
            .map_err(|err| format!("打开系统设置失败：{err}"))?
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("当前平台无需此设置".to_string())
    }
}

pub struct Shot {
    pub image: RgbaImage,
    pub monitor_physical_rect: Option<(i32, i32, u32, u32)>,
    pub monitor_logical_rect: Option<(f64, f64, f64, f64)>,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::Shot;
    use image::RgbaImage;
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HGDIOBJ, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, SRCCOPY,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    pub fn grab() -> Result<Shot, String> {
        unsafe {
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor).map_err(|error| format!("读取鼠标位置失败：{error}"))?;

            let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return Err("读取显示器信息失败".to_string());
            }

            let rect = info.rcMonitor;
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width <= 0 || height <= 0 {
                return Err("显示器尺寸异常".to_string());
            }

            let screen_dc = GetDC(HWND(std::ptr::null_mut()));
            if screen_dc.is_invalid() {
                return Err("获取屏幕设备上下文失败".to_string());
            }
            let memory_dc = CreateCompatibleDC(screen_dc);
            let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
            if memory_dc.is_invalid() || bitmap.is_invalid() {
                if !bitmap.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ::from(bitmap));
                }
                if !memory_dc.is_invalid() {
                    let _ = DeleteDC(memory_dc);
                }
                ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
                return Err("创建截图缓冲区失败".to_string());
            }

            let previous = SelectObject(memory_dc, HGDIOBJ::from(bitmap));
            // 加上 CAPTUREBLT 以捕获分层/透明窗口（如浮层、提示框、亚克力菜单）
            let blit = BitBlt(
                memory_dc,
                0,
                0,
                width,
                height,
                screen_dc,
                rect.left,
                rect.top,
                SRCCOPY | CAPTUREBLT,
            );
            // 遵守 Win32 GetDIBits 契约：调用 GetDIBits 前必须先将 bitmap 从 DC 中取消选中
            SelectObject(memory_dc, previous);

            let result = if let Err(error) = blit {
                Err(format!("复制屏幕画面失败：{error}"))
            } else {
                let mut bitmap_info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width,
                        biHeight: -height,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };

                let mut buffer = vec![0u8; width as usize * height as usize * 4];
                let lines = GetDIBits(
                    memory_dc,
                    bitmap,
                    0,
                    height as u32,
                    Some(buffer.as_mut_ptr() as *mut std::ffi::c_void),
                    &mut bitmap_info,
                    DIB_RGB_COLORS,
                );

                if lines != height {
                    Err("读取截图像素失败".to_string())
                } else {
                    for pixel in buffer.chunks_exact_mut(4) {
                        pixel.swap(0, 2);
                        pixel[3] = 255;
                    }
                    match RgbaImage::from_raw(width as u32, height as u32, buffer) {
                        Some(image) => Ok(Shot {
                            image,
                            monitor_physical_rect: Some((
                                rect.left,
                                rect.top,
                                width as u32,
                                height as u32,
                            )),
                            monitor_logical_rect: None,
                        }),
                        None => Err("截图缓冲区尺寸不匹配".to_string()),
                    }
                }
            };

            let _ = DeleteObject(HGDIOBJ::from(bitmap));
            let _ = DeleteDC(memory_dc);
            ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

            result
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Shot;
    use image::RgbaImage;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    const CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetDisplaysWithPoint(
            point: CGPoint,
            max_displays: u32,
            displays: *mut u32,
            matching_display_count: *mut u32,
        ) -> i32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGDisplayCreateImage(display: u32) -> *mut c_void;
        fn CGImageGetWidth(image: *mut c_void) -> usize;
        fn CGImageGetHeight(image: *mut c_void) -> usize;
        fn CGImageRelease(image: *mut c_void);
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *mut c_void,
            bitmap_info: u32,
        ) -> *mut c_void;
        fn CGContextDrawImage(context: *mut c_void, rect: CGRect, image: *mut c_void);
        fn CGContextRelease(context: *mut c_void);
    }

    pub fn grab() -> Result<Shot, String> {
        // 先显式检查屏幕录制权限：现代 macOS 无权限时 CGDisplayCreateImage 不会返回空指针，
        // 而是返回只有壁纸的空图，提前拦截才能弹出明确的授权引导面板。
        if !crate::macos::has_screen_recording_permission() {
            return Err(
                "未获得「屏幕录制」权限，请到「系统设置 → 隐私与安全性 → 屏幕录制」授权 Xpaste 并重启应用"
                    .to_string(),
            );
        }

        unsafe {
            let (cursor_x, cursor_y) = crate::macos::cursor_position()
                .ok_or_else(|| "读取鼠标位置失败".to_string())?;

            let mut display_id: u32 = 0;
            let mut display_count: u32 = 0;
            let found = CGGetDisplaysWithPoint(
                CGPoint {
                    x: cursor_x,
                    y: cursor_y,
                },
                1,
                &mut display_id,
                &mut display_count,
            );
            if found != 0 || display_count == 0 {
                return Err("找不到鼠标所在的显示器".to_string());
            }

            let bounds = CGDisplayBounds(display_id);
            let cg_image = CGDisplayCreateImage(display_id);
            if cg_image.is_null() {
                return Err("无法获取屏幕画面，请到「系统设置 → 隐私与安全性 → 屏幕录制」授权 Xpaste".to_string());
            }

            let width = CGImageGetWidth(cg_image);
            let height = CGImageGetHeight(cg_image);
            if width == 0 || height == 0 {
                CGImageRelease(cg_image);
                return Err("屏幕画面尺寸异常".to_string());
            }

            let bytes_per_row = width * 4;
            let mut buffer = vec![0u8; bytes_per_row * height];

            let color_space = CGColorSpaceCreateDeviceRGB();
            let context = CGBitmapContextCreate(
                buffer.as_mut_ptr() as *mut c_void,
                width,
                height,
                8,
                bytes_per_row,
                color_space,
                CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
            );

            if context.is_null() {
                CGColorSpaceRelease(color_space);
                CGImageRelease(cg_image);
                return Err("创建绘图上下文失败".to_string());
            }

            CGContextDrawImage(
                context,
                CGRect {
                    origin: CGPoint { x: 0.0, y: 0.0 },
                    size: CGSize {
                        width: width as f64,
                        height: height as f64,
                    },
                },
                cg_image,
            );

            CGContextRelease(context);
            CGColorSpaceRelease(color_space);
            CGImageRelease(cg_image);

            for pixel in buffer.chunks_exact_mut(4) {
                pixel[3] = 255;
            }

            let image = RgbaImage::from_raw(width as u32, height as u32, buffer)
                .ok_or_else(|| "截图缓冲区尺寸不匹配".to_string())?;

            Ok(Shot {
                image,
                monitor_physical_rect: None,
                monitor_logical_rect: Some((
                    bounds.origin.x,
                    bounds.origin.y,
                    bounds.size.width,
                    bounds.size.height,
                )),
            })
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod imp {
    use super::Shot;

    pub fn grab() -> Result<Shot, String> {
        Err("当前平台暂不支持截图".to_string())
    }
}
