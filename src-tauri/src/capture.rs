//! 截图：冻结鼠标所在显示器的画面 → 前端在冻结帧上选区 → Rust 裁剪并写入系统剪贴板。
//!
//! 为什么整条链路都放在 Rust：截图工具的流畅度取决于两件事——抓屏要快、选区确认后
//! 出图要快。抓屏走各平台原生 API（GDI / CoreGraphics）拿到物理像素，前端只负责画选区；
//! 确认时前端只回传一个矩形，裁剪、编码、写剪贴板全在 Rust 里完成，避免把几 MB 的
//! 图片再经 IPC 传回去。
//!
//! 写入系统剪贴板之后什么都不用做：现有的剪贴板监听（`clipboard::start_watcher`）
//! 会自动把截图当作一条普通图片记录存进历史，截图因此天然进入 Xpaste 的历史列表。

use std::sync::{Mutex, OnceLock};

use image::RgbaImage;
use tauri::{AppHandle, Manager};

use crate::clipboard::log_line;

/// 截图浮层窗口的标签。
pub const CAPTURE_WINDOW: &str = "capture";

/// 一次截图会话里冻结下来的画面。
pub struct CaptureFrame {
    /// 整块显示器的画面，物理像素。
    image: RgbaImage,
    /// 显示器矩形（物理像素，左上角原点）。Windows 用它直接定位窗口；
    /// macOS 为 `None`，窗口定位走 Tauri 的显示器查询。
    monitor_rect: Option<(i32, i32, u32, u32)>,
}

static FRAME: OnceLock<Mutex<Option<CaptureFrame>>> = OnceLock::new();

fn frame_slot() -> &'static Mutex<Option<CaptureFrame>> {
    FRAME.get_or_init(|| Mutex::new(None))
}

/// 唤醒截图：抓屏 → 缓存冻结帧 → 铺满显示器显示浮层。
///
/// 抓屏失败（例如 macOS 没给「屏幕录制」权限）时仍然把浮层显示出来，
/// 只是没有画面——浮层会渲染一条明确的错误提示，而不是让用户按了快捷键却毫无反应。
pub fn start(app: &AppHandle) {
    if is_active(app) {
        // 浮层已经开着时再按一次热键 = 取消，符合截图工具的通行直觉。
        cancel(app);
        return;
    }

    match imp::grab() {
        Ok(shot) => {
            log_line(&format!(
                "capture: grabbed {}x{}",
                shot.image.width(),
                shot.image.height()
            ));
            store_frame(CaptureFrame {
                image: shot.image,
                monitor_rect: shot.monitor_rect,
            });
            show_overlay(app, None);
            let _ = tauri::Emitter::emit(app, "capture://shown", ());
        }
        Err(message) => {
            log_line(&format!("capture: grab failed: {message}"));
            clear_frame();
            show_overlay(app, Some(message.clone()));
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

/// 截图浮层当前是否开着。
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
///
/// 窗口本身是不透明的：冻结帧会完整盖住这块屏幕，透明反而会透出底下还在动的画面，
/// 破坏"画面已冻结"的前提。所以这里不需要透明窗口，跨平台也少一个坑。
fn show_overlay(app: &AppHandle, _error: Option<String>) {
    let Some(window) = app.get_webview_window(CAPTURE_WINDOW) else {
        log_line("capture: 截图窗口不存在");
        return;
    };

    // 显示器矩形优先用抓屏时顺手拿到的（Windows），否则按鼠标位置查一次。
    let monitor_rect = frame_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(|frame| frame.monitor_rect));

    if let Some((left, top, width, height)) = monitor_rect {
        let _ = window.set_size(tauri::PhysicalSize::new(width, height));
        let _ = window.set_position(tauri::PhysicalPosition::new(left, top));
    } else if let Some((cursor_x, cursor_y)) = crate::platform::cursor_position() {
        if let Ok(Some(monitor)) = window.monitor_from_point(cursor_x, cursor_y) {
            let scale = positive_scale(monitor.scale_factor());
            let position = monitor.position();
            let size = monitor.size();
            // 顺序不能反：macOS 改尺寸时以左下角为锚点，先定位再放大的话顶边会被顶到屏幕外
            // （窗口初始 800x600，放大到 1440x900 后顶边落在 -300，屏幕下方露出 1/3 且无法框选）。
            // Tauri 的显示器信息统一是物理像素；macOS 的窗口定位用逻辑点，除一次缩放。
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
    // macOS 的浮层被改成了 nonactivating panel（见 main.rs 的 setup），
    // show() 内部的 makeKeyAndOrderFront 已经让它拿到键盘焦点；
    // 再调 set_focus 会激活应用并把系统切回应用所在的空间。
    #[cfg(not(target_os = "macos"))]
    let _ = window.set_focus();

    // 浮层必须真的铺满这块显示器：尺寸或位置不对时，用户看到的就不是"整屏冻结"
    // 而是一块黑边或半屏画面。把实际几何写进日志，省得靠猜。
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

/// 前端渲染用：取当前冻结帧，编码成 PNG data URL。
///
/// 浮层显示的其实是整块屏幕的等比缩小图；真正出图用的是 Rust 里那张原图，
/// 所以这里即便为了传输速度做压缩，也不会影响截图本身的清晰度。
#[derive(serde::Serialize)]
// Tauri 只对命令"入参"做驼峰转换，返回值按 serde 的规则原样序列化。
// 漏掉这一行时前端读到的就是 `data_url`，`<img>` 挂不上 src，窗口纯黑且不报任何错。
#[serde(rename_all = "camelCase")]
pub struct FramePayload {
    /// `data:image/png;base64,...`
    data_url: String,
    /// 原图宽高（物理像素），前端据此把选区换算回原图坐标。
    width: u32,
    height: u32,
}

#[tauri::command]
pub fn capture_frame() -> Result<Option<FramePayload>, String> {
    let started = std::time::Instant::now();
    let slot = frame_slot()
        .lock()
        .map_err(|_| "截图状态读取失败".to_string())?;
    let Some(frame) = slot.as_ref() else {
        log_line("capture: frame requested but none stored");
        return Ok(None);
    };

    let (png, _, _) = crate::models::encode_png_data(
        frame.image.as_raw().clone(),
        i64::from(frame.image.width()),
        i64::from(frame.image.height()),
        None,
    )
    .ok_or_else(|| "截图编码失败".to_string())?;

    let data_url = format!(
        "data:image/png;base64,{}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png)
    );
    log_line(&format!(
        "capture: frame encoded png={}KB url={}KB in {}ms",
        png.len() / 1024,
        data_url.len() / 1024,
        started.elapsed().as_millis()
    ));

    Ok(Some(FramePayload {
        data_url,
        width: frame.image.width(),
        height: frame.image.height(),
    }))
}

/// 前端把关键节点写进应用日志：浮层的显示问题只看 Rust 侧是看不出所以然的
/// （帧有没有送到、`<img>` 有没有解码成功都发生在 WebView 里）。
#[tauri::command]
pub fn capture_log(message: String) {
    log_line(&format!("capture[ui]: {message}"));
}

/// 确认选区：按原图坐标裁剪 → 写入系统剪贴板 → 收起浮层。
///
/// 坐标单位是冻结帧的物理像素，由前端按"显示尺寸 / 原图尺寸"换算后传进来，
/// 这样无论系统缩放比例是多少，裁出来的都是所见即所得的那一块。
#[tauri::command]
pub fn capture_commit(
    app: tauri::AppHandle,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<(), String> {
    let frame = frame_slot()
        .lock()
        .map_err(|_| "截图状态读取失败".to_string())?
        .take()
        .ok_or_else(|| "没有可用的截图".to_string())?;

    let image_width = frame.image.width();
    let image_height = frame.image.height();

    // 选区可能被拖到屏幕外（前端允许拖过边界），统一钳回画面范围内。
    let left = x.min(image_width.saturating_sub(1));
    let top = y.min(image_height.saturating_sub(1));
    let crop_width = width.min(image_width - left);
    let crop_height = height.min(image_height - top);
    if crop_width == 0 || crop_height == 0 {
        return Err("选区太小".to_string());
    }

    let cropped = image::imageops::crop_imm(&frame.image, left, top, crop_width, crop_height).to_image();
    write_image_to_clipboard(&cropped)?;

    log_line(&format!(
        "capture: committed {crop_width}x{crop_height} at ({left},{top})"
    ));

    if let Some(window) = app.get_webview_window(CAPTURE_WINDOW) {
        let _ = window.hide();
    }
    Ok(())
}

/// 确认选区（带标注）：前端已经把这块区域连同标注合成成一张 PNG，
/// 这里只负责解码并写入剪贴板。
///
/// 为什么标注不放回 Rust 画：箭头、矩形、马赛克都好办，文字却要字体文件，
/// 跨平台各带一份字体是笔不小的负担，而且和用户屏幕上看到的字形未必一致。
/// 放在前端画布上画，所见即所得；代价是这一条路径要把图片经 IPC 传回来，
/// 所以只有真的画了标注才走它，没有标注时仍然走 `capture_commit` 的纯裁剪快路径。
#[tauri::command]
pub fn capture_commit_image(app: tauri::AppHandle, data_url: String) -> Result<(), String> {
    // 上限只是防止异常数据把内存打爆；本地自产的数据不会真的这么大。
    const MAX_ENCODED_BYTES: usize = 96 * 1024 * 1024;
    if data_url.len() > MAX_ENCODED_BYTES {
        return Err("截图数据过大".to_string());
    }

    // data URL 形如 `data:image/png;base64,xxxx`，没有前缀时按纯 Base64 处理。
    let encoded = match data_url.split_once(',') {
        Some((_, rest)) => rest,
        None => data_url.as_str(),
    };
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
        .map_err(|error| format!("截图数据解析失败：{error}"))?;

    let image = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("截图数据解析失败：{error}"))?
        .decode()
        .map_err(|error| format!("截图数据解析失败：{error}"))?
        .to_rgba8();

    write_image_to_clipboard(&image)?;
    clear_frame();

    log_line(&format!(
        "capture: committed annotated {}x{}",
        image.width(),
        image.height()
    ));

    if let Some(window) = app.get_webview_window(CAPTURE_WINDOW) {
        let _ = window.hide();
    }
    Ok(())
}

/// 把 RGBA 画面写进系统剪贴板。写入后由剪贴板监听负责入库历史。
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

/// 取消截图。
#[tauri::command]
pub fn capture_cancel(app: tauri::AppHandle) {
    cancel(&app);
}

/// macOS「屏幕录制」权限是否已授予（非 macOS 恒为 true）。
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

/// 主动申请「屏幕录制」权限并返回此刻的状态。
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

/// 打开「系统设置 → 隐私与安全性 → 屏幕录制」。
#[tauri::command]
pub fn open_screen_recording_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        crate::macos::open_screen_recording_settings()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("当前平台无需此设置".to_string())
    }
}

/// 抓屏结果：画面 + 它对应的显示器矩形。
pub struct Shot {
    pub image: RgbaImage,
    /// 物理像素矩形 `(left, top, width, height)`；macOS 交给 Tauri 定位窗口。
    pub monitor_rect: Option<(i32, i32, u32, u32)>,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::Shot;
    use image::RgbaImage;
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, SRCCOPY,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    /// 抓鼠标所在显示器的整块画面。
    ///
    /// 用 GDI 的 BitBlt 而不是 DXGI 桌面复制：后者要处理输出重复、鼠标指针、
    /// 以及不同显卡驱动下的初始化失败；BitBlt 拿到的就是屏幕上当前这一帧，
    /// 截图场景够用，而且不依赖额外的图形特性。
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
                    DeleteObject(HGDIOBJ::from(bitmap));
                }
                if !memory_dc.is_invalid() {
                    DeleteDC(memory_dc);
                }
                ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
                return Err("创建截图缓冲区失败".to_string());
            }

            let previous = SelectObject(memory_dc, HGDIOBJ::from(bitmap));
            let blit = BitBlt(
                memory_dc,
                0,
                0,
                width,
                height,
                screen_dc,
                rect.left,
                rect.top,
                SRCCOPY,
            );

            let mut result = None;
            if let Err(error) = blit {
                result = Some(Err(format!("复制屏幕画面失败：{error}")));
            } else {
                // 负高度 = 自上而下的行序，省得再把整张图上下翻转一遍。
                let mut bitmap_info = BITMAPINFO::default();
                bitmap_info.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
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
                    result = Some(Err("读取截图像素失败".to_string()));
                } else {
                    // GDI 给的是 BGRA，image 要的是 RGBA；alpha 通道没有意义，直接填满。
                    for pixel in buffer.chunks_exact_mut(4) {
                        pixel.swap(0, 2);
                        pixel[3] = 255;
                    }
                    // 这里不能用 `?`：提前返回会跳过下面的 GDI 释放，句柄就漏了。
                    result = Some(match RgbaImage::from_raw(width as u32, height as u32, buffer) {
                        Some(image) => Ok(Shot {
                            image,
                            monitor_rect: Some((rect.left, rect.top, width as u32, height as u32)),
                        }),
                        None => Err("截图缓冲区尺寸不匹配".to_string()),
                    });
                }
            }

            SelectObject(memory_dc, previous);
            DeleteObject(HGDIOBJ::from(bitmap));
            DeleteDC(memory_dc);
            ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

            result.unwrap_or_else(|| Err("截图失败".to_string()))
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

    /// `kCGImageAlphaPremultipliedLast`：RGBA 四个字节按顺序排列，alpha 在最后。
    /// 屏幕画面本身不透明，预乘与直通结果一致。
    const CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetDisplaysWithPoint(
            point: CGPoint,
            max_displays: u32,
            displays: *mut u32,
            matching_display_count: *mut u32,
        ) -> i32;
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

    /// 抓鼠标所在显示器的整块画面。
    ///
    /// 拿到 CGImage 之后不直接读它的像素数据，而是先画进一块自己分配的 RGBA 缓冲区：
    /// CGImage 的像素格式随显示器配置变化（BGRA / 预乘 / 16 位深度都有可能），
    /// 逐种判断容易漏，画一遍则永远得到同一种格式。
    pub fn grab() -> Result<Shot, String> {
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

            let cg_image = CGDisplayCreateImage(display_id);
            if cg_image.is_null() {
                // 没有「屏幕录制」权限时这里必然为空。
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

            // 屏幕画面不透明，alpha 一律填满，避免个别驱动给出半透明像素。
            for pixel in buffer.chunks_exact_mut(4) {
                pixel[3] = 255;
            }

            let image = RgbaImage::from_raw(width as u32, height as u32, buffer)
                .ok_or_else(|| "截图缓冲区尺寸不匹配".to_string())?;

            Ok(Shot {
                image,
                monitor_rect: None,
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
