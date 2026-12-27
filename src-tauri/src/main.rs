// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod classify;
mod clipboard;
mod db;
mod history_repository;
mod keyboard_hook;
mod lan_sync;
#[cfg(target_os = "macos")]
mod macos;
mod models;
mod platform;
mod sdk;
mod window_controller;

use tauri::{Manager, State};
use tauri_plugin_autostart::ManagerExt;

use crate::models::{
    ClipboardItem, HistoryPage, HistoryPageQuery, SyncExportItem, SyncImportItem,
};
use crate::sdk::{ClipboardSdk, ItemSource};

/// 平台无关的快捷键描述，解析自用户在设置里填写的字符串。
///
/// 同一个字符串（例如 `Cmd+Shift+V`）在 Windows 上会落到低级键盘钩子，
/// 在 macOS 上会落到系统全局快捷键，因此这里只保留语义，不保留虚拟键码。
struct HotkeySpec {
    /// 主键，目前仅支持字母 A-Z。
    letter: char,
    ctrl: bool,
    alt: bool,
    shift: bool,
    /// Windows 徽标键 / macOS Command 键。
    meta: bool,
}

impl HotkeySpec {
    /// 严格校验快捷键：必须至少包含一个修饰键和一个有效字母键（A-Z），
    /// 严禁无修饰单键劫持整个系统的字母输入，macOS 上严禁抢占系统粘贴键 Cmd+V。
    fn parse(hotkey: &str) -> Result<Self, String> {
        let trimmed = hotkey.trim();
        if trimmed.is_empty() {
            return Err("快捷键不能为空".to_string());
        }
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut meta = false;
        let mut letter: Option<char> = None;

        for raw in trimmed.split('+') {
            let token = raw.trim().to_uppercase();
            if token.is_empty() {
                return Err(format!("快捷键格式无效：{hotkey}"));
            }
            match token.as_str() {
                "CTRL" | "CONTROL" => ctrl = true,
                "ALT" | "OPTION" => alt = true,
                "SHIFT" => shift = true,
                "SUPER" | "WIN" | "CMD" | "COMMAND" | "META" => meta = true,
                other => {
                    if let Some(ch) = single_letter(other) {
                        if letter.is_some() {
                            return Err(format!("快捷键只能包含一个主按键：{hotkey}"));
                        }
                        letter = Some(ch);
                    } else {
                        return Err(format!("不支持的按键（仅支持修饰键 + A-Z）：{raw}"));
                    }
                }
            }
        }

        let Some(letter) = letter else {
            return Err(format!("快捷键缺少 A-Z 主按键：{hotkey}"));
        };
        if !(ctrl || alt || shift || meta) {
            return Err("快捷键必须包含至少一个修饰键（Ctrl/Alt/Shift/Win/Cmd）".to_string());
        }
        if cfg!(target_os = "macos") && meta && !ctrl && !alt && !shift && letter == 'V' {
            return Err("macOS 上不能绑定 Cmd+V（会劫持系统正常粘贴），请加上 Shift 或换其他组合".to_string());
        }

        Ok(HotkeySpec {
            letter,
            ctrl,
            alt,
            shift,
            meta,
        })
    }

    fn canonical(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push(if cfg!(target_os = "macos") { "Option" } else { "Alt" });
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.meta {
            parts.push(if cfg!(target_os = "macos") { "Cmd" } else { "Win" });
        }
        let mut out = parts.join("+");
        out.push('+');
        out.push(self.letter);
        out
    }

    fn same_combo(&self, other: &Self) -> bool {
        self.letter == other.letter
            && self.ctrl == other.ctrl
            && self.alt == other.alt
            && self.shift == other.shift
            && self.meta == other.meta
    }

    /// 当前平台的默认快捷键。
    ///
    /// Windows 上抢占系统 Win+V 是设计目标（覆盖原生剪贴板历史）；
    /// macOS 上 ⌘V 是所有应用的粘贴键，全局抢占会破坏正常粘贴，
    /// 因此默认改用 ⌘⇧V——这也是 Mac 剪贴板管理器的通行做法。
    fn default_for_platform() -> &'static str {
        if cfg!(target_os = "windows") {
            "Win+V"
        } else if cfg!(target_os = "macos") {
            "Cmd+Shift+V"
        } else {
            "Ctrl+Shift+V"
        }
    }

    /// 截图快捷键的平台默认值。
    ///
    /// Windows 上 Alt+A 不与系统快捷键冲突；macOS 上 ⌘⇧A 也避开了系统的
    /// ⌘⇧4 / ⌘⇧5（系统截图），以及微信的 Ctrl+⌘A。
    fn default_capture_for_platform() -> &'static str {
        if cfg!(target_os = "windows") {
            "Alt+A"
        } else if cfg!(target_os = "macos") {
            "Cmd+Shift+A"
        } else {
            "Ctrl+Shift+A"
        }
    }

    /// Windows 虚拟键码，A-Z 恰好对应 0x41-0x5A。
    #[cfg(target_os = "windows")]
    fn virtual_key_code(&self) -> u32 {
        self.letter as u32
    }
}

#[cfg(not(target_os = "windows"))]
impl HotkeySpec {
    /// 映射到 global-hotkey 的按键枚举。
    fn code(&self) -> Option<tauri_plugin_global_shortcut::Code> {
        use tauri_plugin_global_shortcut::Code;

        Some(match self.letter {
            'A' => Code::KeyA,
            'B' => Code::KeyB,
            'C' => Code::KeyC,
            'D' => Code::KeyD,
            'E' => Code::KeyE,
            'F' => Code::KeyF,
            'G' => Code::KeyG,
            'H' => Code::KeyH,
            'I' => Code::KeyI,
            'J' => Code::KeyJ,
            'K' => Code::KeyK,
            'L' => Code::KeyL,
            'M' => Code::KeyM,
            'N' => Code::KeyN,
            'O' => Code::KeyO,
            'P' => Code::KeyP,
            'Q' => Code::KeyQ,
            'R' => Code::KeyR,
            'S' => Code::KeyS,
            'T' => Code::KeyT,
            'U' => Code::KeyU,
            'V' => Code::KeyV,
            'W' => Code::KeyW,
            'X' => Code::KeyX,
            'Y' => Code::KeyY,
            'Z' => Code::KeyZ,
            _ => return None,
        })
    }
}

fn single_letter(token: &str) -> Option<char> {
    let mut chars = token.chars();
    let letter = chars.next()?;
    if chars.next().is_some() || !letter.is_ascii_alphabetic() {
        return None;
    }
    Some(letter.to_ascii_uppercase())
}

/// 让快捷键立即生效。
///
/// Windows 走低级键盘钩子：可以抢占系统已占用的 Win 组合键；
/// 其余平台走 tauri-plugin-global-shortcut（macOS 底层是 Carbon 热键注册）。
///
/// 两套实现都按"槽位"注册：面板和截图各占一个槽位，换绑只影响自己，
/// 不会把另一条热键从系统里注销掉。
#[cfg(target_os = "windows")]
fn apply_hotkey(app: &tauri::AppHandle, hotkey: &str) -> Result<String, String> {
    let spec = HotkeySpec::parse(hotkey)?;
    let canonical = spec.canonical();
    let app_handle = app.clone();

    keyboard_hook::register_hotkey(
        "popup",
        spec.virtual_key_code(),
        spec.ctrl,
        spec.alt,
        spec.shift,
        spec.meta,
        move || {
            let handle = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                let _ = window_controller::toggle_popup(&handle);
            });
        },
    )?;
    Ok(canonical)
}

/// Windows：注册截图热键。
#[cfg(target_os = "windows")]
fn apply_capture_hotkey(app: &tauri::AppHandle, hotkey: &str) -> Result<String, String> {
    let spec = HotkeySpec::parse(hotkey)?;
    let canonical = spec.canonical();
    let app_handle = app.clone();

    keyboard_hook::register_hotkey(
        "capture",
        spec.virtual_key_code(),
        spec.ctrl,
        spec.alt,
        spec.shift,
        spec.meta,
        move || {
            let handle = app_handle.clone();
            tauri::async_runtime::spawn(async move { capture::start(&handle) });
        },
    )?;
    Ok(canonical)
}

#[cfg(not(target_os = "windows"))]
fn register_global_shortcut<F>(
    app: &tauri::AppHandle,
    slot: &'static str,
    hotkey: &str,
    action: F,
) -> Result<String, String>
where
    F: Fn(&tauri::AppHandle) + Send + Sync + 'static,
{
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, Modifiers, Shortcut};

    static REGISTERED: OnceLock<Mutex<HashMap<&'static str, Shortcut>>> = OnceLock::new();

    let spec = HotkeySpec::parse(hotkey)?;
    let canonical = spec.canonical();
    let code = spec
        .code()
        .ok_or_else(|| format!("不支持的按键（目前仅支持 A-Z）：{hotkey}"))?;

    let mut modifiers = Modifiers::empty();
    if spec.ctrl {
        modifiers |= Modifiers::CONTROL;
    }
    if spec.alt {
        modifiers |= Modifiers::ALT;
    }
    if spec.shift {
        modifiers |= Modifiers::SHIFT;
    }
    if spec.meta {
        modifiers |= Modifiers::SUPER;
    }

    let shortcut = Shortcut::new((!modifiers.is_empty()).then_some(modifiers), code);
    let manager = app.global_shortcut();
    let registry = REGISTERED.get_or_init(|| Mutex::new(HashMap::new()));

    let previous = {
        let mut map = registry.lock().unwrap_or_else(|e| e.into_inner());
        if map.iter().any(|(k, v)| *k != slot && *v == shortcut) {
            return Err("该快捷键已被另一项功能占用，请换一个组合键".to_string());
        }
        map.remove(slot)
    };

    if let Some(prev) = previous {
        let _ = manager.unregister(prev);
    }

    let action = std::sync::Arc::new(action);
    let action_for_new = action.clone();
    if let Err(error) = manager.on_shortcut(shortcut, move |app, _shortcut, event| {
        if event.state() != tauri_plugin_global_shortcut::ShortcutState::Pressed {
            return;
        }
        action_for_new(app);
    }) {
        // 注册失败时尽量回滚旧热键，避免两个热键都失效
        if let Some(prev) = previous {
            let action_for_rollback = action.clone();
            if manager
                .on_shortcut(prev, move |app, _shortcut, event| {
                    if event.state() != tauri_plugin_global_shortcut::ShortcutState::Pressed {
                        return;
                    }
                    action_for_rollback(app);
                })
                .is_ok()
            {
                registry.lock().unwrap_or_else(|e| e.into_inner()).insert(slot, prev);
            }
        }
        return Err(format!("注册全局快捷键失败（可能已被其他应用占用）：{error}"));
    }

    registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(slot, shortcut);

    Ok(canonical)
}

#[cfg(not(target_os = "windows"))]
fn apply_hotkey(app: &tauri::AppHandle, hotkey: &str) -> Result<String, String> {
    register_global_shortcut(app, "popup", hotkey, |app| {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = window_controller::toggle_popup(&handle);
        });
    })
}

#[cfg(not(target_os = "windows"))]
fn apply_capture_hotkey(app: &tauri::AppHandle, hotkey: &str) -> Result<String, String> {
    register_global_shortcut(app, "capture", hotkey, |app| {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move { capture::start(&handle) });
    })
}

struct AppState {
    sdk: ClipboardSdk,
}

#[tauri::command]
async fn list_history(
    state: State<'_, AppState>,
    limit: Option<i64>,
) -> Result<Vec<ClipboardItem>, String> {
    state.sdk.list_history("", limit).await
}

#[tauri::command]
async fn search_history(
    state: State<'_, AppState>,
    query: String,
    limit: Option<i64>,
) -> Result<Vec<ClipboardItem>, String> {
    state.sdk.list_history(&query, limit).await
}

#[tauri::command]
async fn get_history_page(
    state: State<'_, AppState>,
    query: HistoryPageQuery,
) -> Result<HistoryPage, String> {
    state.sdk.history_page(query).await
}

#[tauri::command]
async fn set_clipboard(
    state: State<'_, AppState>,
    id: i64,
    source: Option<String>,
) -> Result<(), String> {
    state
        .sdk
        .copy_item(ItemSource::parse(source.as_deref()), id)
        .await
}

#[tauri::command]
async fn get_clipboard_image(
    state: State<'_, AppState>,
    id: i64,
    thumbnail: Option<bool>,
    source: Option<String>,
) -> Result<String, String> {
    state
        .sdk
        .image_base64(ItemSource::parse(source.as_deref()), id, thumbnail.unwrap_or(false))
        .await
}

#[tauri::command]
async fn save_clipboard_text(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    text: String,
) -> Result<(), String> {
    state.sdk.save_text(text).await?;
    let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    Ok(())
}

#[tauri::command]
async fn save_clipboard_image(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    image_base64: String,
) -> Result<(), String> {
    state.sdk.save_png_base64(image_base64).await?;
    let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    Ok(())
}

#[tauri::command]
async fn clear_history(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.sdk.clear_history().await?;
    let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    Ok(())
}

#[tauri::command]
async fn delete_history_item(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> Result<(), String> {
    state.sdk.delete_item(id).await?;
    let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    Ok(())
}

#[tauri::command]
async fn delete_history_items(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> Result<u64, String> {
    let deleted = state.sdk.delete_items(&ids).await?;
    if deleted > 0 {
        let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    }
    Ok(deleted)
}

#[tauri::command]
async fn delete_history_by_format(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    format: String,
) -> Result<u64, String> {
    let deleted = state.sdk.delete_by_format(&format).await?;
    if deleted > 0 {
        let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    }
    Ok(deleted)
}

#[tauri::command]
async fn delete_history_by_category(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    category: String,
) -> Result<u64, String> {
    let deleted = state.sdk.delete_by_category(&category).await?;
    if deleted > 0 {
        let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    }
    Ok(deleted)
}

#[tauri::command]
async fn delete_history_by_date(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    start_ts: i64,
    end_ts: i64,
) -> Result<u64, String> {
    let deleted = state.sdk.delete_by_date(start_ts, end_ts).await?;
    if deleted > 0 {
        let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    }
    Ok(deleted)
}

#[tauri::command]
async fn get_format_stats(state: State<'_, AppState>) -> Result<Vec<(String, i64)>, String> {
    state.sdk.format_stats().await
}

#[tauri::command]
async fn get_category_stats(state: State<'_, AppState>) -> Result<Vec<(String, i64)>, String> {
    state.sdk.category_stats().await
}

#[tauri::command]
async fn toggle_favorite(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> Result<bool, String> {
    let favorited = state.sdk.toggle_favorite(id).await?;
    // 复用数据变更广播：两个窗口的既有监听会各自刷新列表和星标状态。
    let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    Ok(favorited)
}

#[tauri::command]
async fn remove_favorite(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> Result<(), String> {
    state.sdk.remove_favorite(id).await?;
    let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    Ok(())
}

#[tauri::command]
async fn list_favorites(
    state: State<'_, AppState>,
    query: Option<String>,
    format: Option<String>,
    limit: Option<i64>,
) -> Result<Vec<ClipboardItem>, String> {
    state
        .sdk
        .list_favorites(query.as_deref().unwrap_or(""), format, limit)
        .await
}

/// 多设备同步：取出本地新增的记录（支持复合游标 `(since_ts, since_id)`）。
#[tauri::command]
async fn sync_export_items(
    state: State<'_, AppState>,
    since_ts: i64,
    since_id: Option<i64>,
    limit: Option<i64>,
    include_images: Option<bool>,
) -> Result<Vec<SyncExportItem>, String> {
    state
        .sdk
        .sync_export(since_ts, since_id, limit, include_images.unwrap_or(false))
        .await
}

/// 多设备同步：接收对端解密后的记录，返回真正新增的条数。
///
/// 有新记录才广播 `clipboard://updated`——主窗口和快捷面板都靠这个事件刷新，
/// 没有新内容时不发，避免一次空同步把两个列表都重建一遍。
#[tauri::command]
async fn sync_import_items(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    items: Vec<SyncImportItem>,
) -> Result<u64, String> {
    let inserted = state.sdk.sync_import(items).await?;
    if inserted > 0 {
        let _ = tauri::Emitter::emit(&app, "clipboard://updated", ());
    }
    Ok(inserted)
}

/// Windows：隐藏面板 → 把焦点还给呼出面板前的窗口 → 模拟 Ctrl+V。
///
/// 抽成独立函数是因为内容来源有两条：历史记录（按 id 复制）和编辑器里的
/// 任意文本。投递这一段完全一致，差别只在往剪贴板里塞什么。
#[cfg(target_os = "windows")]
async fn deliver_to_frontmost(app: &tauri::AppHandle) -> Result<(), String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
    };

    // 趁本应用仍持有前台特权先把焦点还给原窗口，再隐藏面板，避免触发 Windows 前台锁拒绝。
    let restore_res = window_controller::restore_previous_window();
    window_controller::hide_panels(app);
    tokio::time::sleep(tokio::time::Duration::from_millis(80)).await;
    if restore_res.is_err() {
        let _ = window_controller::restore_previous_window();
    }

    tokio::time::sleep(tokio::time::Duration::from_millis(70)).await;

    // 模拟 Ctrl+V 前先释放用户可能按住的 Shift/Alt/Win，防止拼出 Ctrl+Shift+V 等意外组合
    unsafe {
        let mut inputs: Vec<INPUT> = Vec::with_capacity(8);
        for vk in [VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN] {
            if (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: vk,
                            dwFlags: KEYEVENTF_KEYUP,
                            ..Default::default()
                        },
                    },
                });
            }
        }
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    ..Default::default()
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_V,
                    ..Default::default()
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_V,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CONTROL,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        });

        let result = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if result == 0 {
            return Err("模拟按键失败".to_string());
        }
    }

    Ok(())
}

#[cfg(target_os = "macos")]
async fn deliver_to_frontmost(app: &tauri::AppHandle) -> Result<(), String> {
    let trusted = macos::has_accessibility_permission();
    clipboard::log_line(&format!("paste: accessibility_trusted={trusted}"));
    if !trusted {
        return Err(
            "已复制到剪贴板。要自动粘贴，请到「设置 → 通用 → 自动粘贴权限」点「一键修复」。"
                .to_string(),
        );
    }

    // 仅当主窗口未在前台显示时才调用 app.hide()，避免粘贴顺带把打开的主窗口隐藏掉
    let main_visible = app
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);
    window_controller::hide_panels(app);
    if !main_visible {
        let _ = app.hide();
    }

    // 轮询直到本应用的浮层窗口确实交还 key window 焦点，避免无效的 layer-0 检查
    let mut waited_ms = 0u64;
    while window_controller::own_window_is_frontmost(app) && waited_ms < 600 {
        tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
        waited_ms += 20;
    }

    tokio::time::sleep(tokio::time::Duration::from_millis(80)).await;

    let result = macos::simulate_paste();
    clipboard::log_line(&format!("paste: simulate_paste -> {result:?}"));
    result
}

/// 其余平台暂不支持模拟按键，退化为写入剪贴板并收起面板。
#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
async fn deliver_to_frontmost(app: &tauri::AppHandle) -> Result<(), String> {
    window_controller::hide_panels(app);
    Ok(())
}

/// 把一条历史记录写进剪贴板，再投递到用户原本所在的窗口。
#[tauri::command]
async fn set_clipboard_and_paste(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: i64,
    source: Option<String>,
) -> Result<(), String> {
    state
        .sdk
        .copy_item(ItemSource::parse(source.as_deref()), id)
        .await?;
    deliver_to_frontmost(&app).await
}

/// 把任意文本写进系统剪贴板并抑制监听器回环重录。
fn write_text_to_clipboard(text: &str, secret: bool) -> Result<(), String> {
    if secret {
        clipboard::suppress_next_secret_copy();
    } else {
        clipboard::suppress_self_write_text(text);
    }
    let mut clipboard =
        arboard::Clipboard::new().map_err(|err| format!("写入剪贴板失败：{err}"))?;
    clipboard
        .set_text(text.to_string())
        .map_err(|err| format!("写入剪贴板失败：{err}"))
}

#[tauri::command]
async fn paste_text(app: tauri::AppHandle, text: String) -> Result<(), String> {
    let to_write = text.clone();
    tokio::task::spawn_blocking(move || write_text_to_clipboard(&to_write, false))
        .await
        .map_err(|err| format!("写入剪贴板线程异常：{err}"))??;
    deliver_to_frontmost(&app).await
}

#[tauri::command]
async fn copy_text(text: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || write_text_to_clipboard(&text, false))
        .await
        .map_err(|err| format!("写入剪贴板线程异常：{err}"))?
}

/// 复制敏感文本（如多设备同步码）到系统剪贴板，不录入剪贴板历史且不被同步。
#[tauri::command]
async fn copy_secret_text(text: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || write_text_to_clipboard(&text, true))
        .await
        .map_err(|err| format!("写入剪贴板线程异常：{err}"))?
}

/// 取一条记录的完整文本。列表返回的是截断版，编辑器插入素材时必须拿原文。
#[tauri::command]
async fn get_item_text(
    state: State<'_, AppState>,
    id: i64,
    source: Option<String>,
) -> Result<String, String> {
    state
        .sdk
        .item_text(ItemSource::parse(source.as_deref()), id)
        .await
}

/// 收起整套浮层（面板 + 编辑器）。Esc、标题栏关闭、失焦走同一条路径。
#[tauri::command]
fn hide_popup(app: tauri::AppHandle) -> Result<(), String> {
    window_controller::hide_panels(&app);
    Ok(())
}

/// 打开编辑器窗口：贴在快捷面板右侧，面板本身不动。
#[tauri::command]
fn open_editor(app: tauri::AppHandle) -> Result<(), String> {
    window_controller::open_editor(&app)
}

/// 关闭编辑器窗口，把键盘焦点还给快捷面板。
#[tauri::command]
fn close_editor(app: tauri::AppHandle) -> Result<(), String> {
    window_controller::close_editor(&app)
}

/// 展开 / 收起编辑器右侧的历史栏（窗口朝背离面板的方向变宽，贴着面板的那条边不动）。
#[tauri::command]
fn set_editor_sidebar(app: tauri::AppHandle, open: bool) -> Result<(), String> {
    window_controller::set_editor_sidebar(&app, open)
}

/// 编辑器是否开着。面板失焦时要靠它判断"焦点是去了编辑器，还是去了别的应用"。
#[tauri::command]
fn is_editor_visible(app: tauri::AppHandle) -> bool {
    app.get_webview_window("editor")
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false)
}

/// 焦点是否还在本应用的浮层上。用于区分"焦点去了自己的编辑器"和"切到了别的应用"。
#[tauri::command]
fn is_own_window_frontmost(app: tauri::AppHandle) -> bool {
    window_controller::own_window_is_frontmost(&app)
}

#[tauri::command]
async fn list_history_by_date(
    state: State<'_, AppState>,
    start_ts: i64,
    end_ts: i64,
    limit: Option<i64>,
) -> Result<Vec<ClipboardItem>, String> {
    state
        .sdk
        .list_history_by_date("", start_ts, end_ts, limit)
        .await
}

#[tauri::command]
async fn search_history_by_date(
    state: State<'_, AppState>,
    query: String,
    start_ts: i64,
    end_ts: i64,
    limit: Option<i64>,
) -> Result<Vec<ClipboardItem>, String> {
    state
        .sdk
        .list_history_by_date(&query, start_ts, end_ts, limit)
        .await
}

#[tauri::command]
async fn get_cursor_position() -> Result<(i32, i32), String> {
    platform::cursor_position()
        .map(|(x, y)| (x as i32, y as i32))
        .ok_or_else(|| "当前平台不支持读取鼠标位置".to_string())
}

#[tauri::command]
async fn get_hotkey(app: tauri::AppHandle) -> Result<String, String> {
    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let config_file = config_dir.join("hotkey.txt");

    if config_file.exists() {
        let raw = std::fs::read_to_string(config_file).unwrap_or_default();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    Ok(HotkeySpec::default_for_platform().to_string())
}

#[tauri::command]
async fn set_hotkey(app: tauri::AppHandle, hotkey: String) -> Result<(), String> {
    // 校验并与截图热键互斥：先校验并注册，成功后再落盘，防止坏配置锁死启动
    let spec = HotkeySpec::parse(&hotkey)?;
    let capture_raw = get_capture_hotkey(app.clone()).await.unwrap_or_default();
    if let Ok(capture_spec) = HotkeySpec::parse(&capture_raw) {
        if spec.same_combo(&capture_spec) {
            return Err("快捷面板热键与截图热键不能相同".to_string());
        }
    }

    let canonical = apply_hotkey(&app, &hotkey)?;

    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&config_dir).map_err(|e| e.to_string())?;
    std::fs::write(config_dir.join("hotkey.txt"), &canonical).map_err(|e| e.to_string())?;
    Ok(())
}

fn capture_hotkey_path(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    Ok(config_dir.join("capture_hotkey.txt"))
}

#[tauri::command]
async fn get_capture_hotkey(app: tauri::AppHandle) -> Result<String, String> {
    let path = capture_hotkey_path(&app)?;
    if path.exists() {
        let raw = std::fs::read_to_string(path).unwrap_or_default();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    Ok(HotkeySpec::default_capture_for_platform().to_string())
}

#[tauri::command]
async fn set_capture_hotkey(app: tauri::AppHandle, hotkey: String) -> Result<(), String> {
    let spec = HotkeySpec::parse(&hotkey)?;
    let popup_raw = get_hotkey(app.clone()).await.unwrap_or_default();
    if let Ok(popup_spec) = HotkeySpec::parse(&popup_raw) {
        if spec.same_combo(&popup_spec) {
            return Err("截图热键与快捷面板热键不能相同".to_string());
        }
    }

    let canonical = apply_capture_hotkey(&app, &hotkey)?;

    let path = capture_hotkey_path(&app)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, &canonical).map_err(|e| e.to_string())?;
    Ok(())
}

/// 当前是否已被授予「辅助功能」权限（只查询，不弹窗）。
///
/// 供前端在设置页/错误提示里判断要不要给"去授权"入口，非 macOS 平台恒为 true。
#[tauri::command]
fn check_accessibility_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::has_accessibility_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// 主动申请「辅助功能」权限并返回当前状态。
///
/// 会触发系统授权引导。必须走这个接口而不是让用户自己去列表里翻开关：
/// 只有这样系统才把当前这份二进制登记进去，避免"开关是开的但程序仍无权限"。
#[tauri::command]
fn request_accessibility_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::request_accessibility_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// 一键修复「辅助功能」授权的结果。
#[derive(serde::Serialize)]
struct AccessibilityRepair {
    /// 修复动作执行完之后此刻的授权状态
    trusted: bool,
    /// 面向用户的说明，界面直接展示，不需要再自行拼文案
    message: String,
}

/// 一键修复「辅助功能」授权：删掉旧记录 → 用当前二进制重新申请 → 打开设置页。
///
/// 三步顺序不能颠倒。TCC 的记录绑定在「代码签名指定要求」上，应用换签名之后
/// 旧记录虽然还显示为开启，却永远匹配不上新二进制；不先删除，用户无论怎么拨开关
/// 都不会生效——这正是「系统设置里明明允许了、程序还是说没权限」的成因。
#[tauri::command]
async fn repair_accessibility_permission(
    app: tauri::AppHandle,
) -> Result<AccessibilityRepair, String> {
    #[cfg(target_os = "macos")]
    {
        let bundle_id = app.config().identifier.clone();
        let mut notes: Vec<String> = Vec::new();

        let reset_result = tokio::task::spawn_blocking(move || macos::reset_accessibility_grant(&bundle_id))
            .await
            .map_err(|err| format!("重置授权线程异常：{err}"))?;
        match reset_result {
            Ok(()) => {
                clipboard::log_line("repair: tccutil reset Accessibility ok");
                notes.push("已清除旧的授权记录".to_string());
            }
            Err(error) => {
                clipboard::log_line(&format!("repair: tccutil reset failed: {error}"));
                notes.push(format!("清除旧记录失败（{error}）"));
            }
        }

        tokio::time::sleep(tokio::time::Duration::from_millis(400)).await;

        let trusted = tokio::task::spawn_blocking(macos::request_accessibility_permission)
            .await
            .unwrap_or(false);
        clipboard::log_line(&format!("repair: request_accessibility -> trusted={trusted}"));
        if trusted {
            notes.push("已经获得授权，可以自动粘贴了".to_string());
            return Ok(AccessibilityRepair { trusted, message: notes.join("；") });
        }

        let opened = tokio::task::spawn_blocking(macos::open_accessibility_settings)
            .await
            .ok()
            .and_then(Result::ok)
            .is_some();
        notes.push(if opened {
            "请在打开的列表里打开 Xpaste 的开关，回到这里会自动刷新".to_string()
        } else {
            "请手动打开「系统设置 → 隐私与安全性 → 辅助功能」，打开 Xpaste 的开关".to_string()
        });

        Ok(AccessibilityRepair { trusted, message: notes.join("；") })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Ok(AccessibilityRepair {
            trusted: true,
            message: "当前平台无需此授权".to_string(),
        })
    }
}

/// 打开「系统设置 → 隐私与安全性 → 辅助功能」。
#[tauri::command]
async fn open_accessibility_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        tokio::task::spawn_blocking(macos::open_accessibility_settings)
            .await
            .map_err(|err| format!("打开系统设置失败：{err}"))?
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("当前平台无需此设置".to_string())
    }
}

/// Dock 图标可见性的配置文件。
///
/// 单独存一个文件而不是塞进 hotkey.txt：两者独立读写，避免为了改一个开关
/// 去解析另一份配置。
fn dock_config_path(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    Ok(config_dir.join("dock_icon.txt"))
}

/// Dock 图标是否可见。默认 false：本应用常驻托盘，Dock 图标属于噪声。
#[tauri::command]
fn get_dock_visible(app: tauri::AppHandle) -> Result<bool, String> {
    let path = dock_config_path(&app)?;
    Ok(std::fs::read_to_string(path)
        .map(|value| value.trim() == "visible")
        .unwrap_or(false))
}

/// 切换 Dock 图标可见性，立即生效并落盘。
#[tauri::command]
fn set_dock_visible(app: tauri::AppHandle, visible: bool) -> Result<(), String> {
    let path = dock_config_path(&app)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, if visible { "visible" } else { "hidden" })
        .map_err(|e| e.to_string())?;

    #[cfg(target_os = "macos")]
    app.set_dock_visibility(visible).map_err(|e| e.to_string())?;

    Ok(())
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn main() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init());

    #[cfg(not(target_os = "windows"))]
    let builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());

    let result = builder
        .setup(|app| {
            let app_data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&app_data_dir)?;
            let log_path = app_data_dir.join("clipboard.log");
            clipboard::init_logger(log_path);
            let db_path = app_data_dir.join("clipboard.db");
            let pool = tauri::async_runtime::block_on(db::init_db(&db_path))?;
            let optimize_pool = pool.clone();
            let optimize_path = db_path.clone();
            let sdk = ClipboardSdk::new(pool);
            app.manage(AppState { sdk: sdk.clone() });
            let handle = app.handle().clone();
            let handle_for_optimize = app.handle().clone();
            clipboard::start_watcher(handle, sdk);

            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(12));
                tauri::async_runtime::block_on(async move {
                    match db::optimize_image_storage(&optimize_pool, &optimize_path).await {
                        Ok(report) => {
                            clipboard::log_line(&format!(
                                "storage: image optimize done, converted={} deleted={} size={}MB->{}MB",
                                report.converted,
                                report.deleted,
                                report.size_before / 1_048_576,
                                report.size_after / 1_048_576
                            ));
                            if report.deleted > 0 {
                                let _ = tauri::Emitter::emit(
                                    &handle_for_optimize,
                                    "clipboard://updated",
                                    (),
                                );
                            }
                        }
                        Err(error) => {
                            clipboard::log_line(&format!("storage: image optimize failed: {error}"))
                        }
                    }
                });
            });

            // 首次运行时，默认开启自启动
            let first_run_flag = app_data_dir.join(".first_run");
            if !first_run_flag.exists() {
                // 原本这里是 let _ = ，失败时一点线索都不留；
                // 自启动在 macOS 上依赖 LaunchAgent，失败原因值得记进日志。
                if let Err(error) = app.handle().autolaunch().enable() {
                    clipboard::log_line(&format!("autostart: 首次运行开启自启动失败: {error}"));
                }
                std::fs::File::create(first_run_flag)?;
            }

            // 启动自检：把「当前这份二进制」的路径、签名摘要与授权状态写进日志。
            //
            // 排查「授权了还是粘贴不了」时，唯一可靠的依据就是这几行——它能证明
            // 系统认的是哪一份二进制、以及签名会不会随重新编译而变化。
            #[cfg(target_os = "macos")]
            {
                let exe = std::env::current_exe()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|_| "?".to_string());
                clipboard::log_line(&format!(
                    "startup: exe={exe} trusted={}",
                    macos::has_accessibility_permission()
                ));

                // 签名诊断涉及调用外部 /usr/bin/codesign，放后台线程避免阻塞窗口启动
                let bundle = std::env::current_exe().ok().and_then(|path| {
                    path.parent()
                        .and_then(|p| p.parent())
                        .and_then(|p| p.parent())
                        .map(|p| p.to_path_buf())
                });
                if let Some(bundle) = bundle {
                    std::thread::spawn(move || {
                        clipboard::log_line(&format!(
                            "startup: bundle={} {}",
                            bundle.display(),
                            macos::signing_diagnostics(&bundle)
                        ));
                        if bundle.to_string_lossy().starts_with("/Volumes/") {
                            clipboard::log_line(
                                "startup: 警告 — 当前从 DMG 卷内直接运行，请先拖进「应用程序」再打开",
                            );
                        }
                    });
                }
            }

            // 设置系统托盘菜单
            use tauri::{
                menu::{Menu, MenuItem, PredefinedMenuItem},
                tray::TrayIconBuilder,
            };

            let show_item = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
            let capture_item = MenuItem::with_id(app, "capture", "截图", true, None::<&str>)?;
            let separator = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItem::with_id(app, "quit", "退出应用", true, None::<&str>)?;
            let menu =
                Menu::with_items(app, &[&show_item, &capture_item, &separator, &quit_item])?;

            let app_handle_for_click = app.handle().clone();
            let app_handle_for_menu = app.handle().clone();

            let mut tray_builder = TrayIconBuilder::with_id("main").tooltip("Xpaste").menu(&menu);

            // 托盘图标：macOS 的默认窗口图标来自 bundle 里的 icns/png。
            // 这里做一次存在性判断，避免图标缺失时 unwrap 直接把应用打崩——
            // 托盘是本应用唯一常驻入口，宁可少个图标也不能崩在启动阶段。
            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }

            // macOS 上托盘左键默认会弹出菜单，和「左键显示主窗口」打架：
            // 关掉之后左键 = 显示主窗口、右键 = 菜单，行为与 Windows 版一致。
            #[cfg(target_os = "macos")]
            {
                tray_builder = tray_builder.show_menu_on_left_click(false);
            }

            let _tray = tray_builder
                .on_menu_event(move |_app, event| match event.id.as_ref() {
                    "show" => {
                        show_main_window(&app_handle_for_menu);
                    }
                    "capture" => {
                        capture::start(&app_handle_for_menu);
                    }
                    "quit" => {
                        keyboard_hook::unregister_hotkey();
                        app_handle_for_menu.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(move |_tray, event| {
                    if let tauri::tray::TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        button_state: tauri::tray::MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(&app_handle_for_click);
                    }
                })
                .build(app)?;

            // 主窗口关闭事件处理：隐藏而不是退出
            if let Some(main_window) = app.get_webview_window("main") {
                let window = main_window.clone();
                main_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                });
            }

            // 三个浮层窗口都要脱离默认的「空间归属」：
            //  - 面板：全屏应用里呼出时不能被系统丢到桌面
            //  - 编辑器：与面板成组出现，通常落在同一个空间
            //  - 截图：必须盖在用户正在看的那个空间之上，否则用户截的是别的桌面
            // 不设这一步，全屏场景下窗口会被放到桌面上，看起来像"没反应"。
            // AppKit 的对象只能在主线程收发消息，setup 正好在主线程。
            #[cfg(target_os = "macos")]
            for label in ["popup", "editor", "capture"] {
                let Some(window) = app.get_webview_window(label) else {
                    continue;
                };
                match window.ns_window() {
                    Ok(handle) => match macos::configure_popup_panel(handle) {
                        Ok(behavior) => clipboard::log_line(&format!(
                            "{label}: 已转为 NSPanel（nonactivating + level 101），collectionBehavior=0x{behavior:x}"
                        )),
                        Err(error) => {
                            clipboard::log_line(&format!("{label}: 配置浮层失败: {error}"))
                        }
                    },
                    Err(error) => {
                        clipboard::log_line(&format!("{label}: 取不到 NSWindow 句柄: {error}"))
                    }
                }
            }

            if let Some(popup_window) = app.get_webview_window("popup") {
                let window = popup_window.clone();
                popup_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                });
            }

            if let Some(editor_window) = app.get_webview_window("editor") {
                let window = editor_window.clone();
                editor_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                });
            }

            // 截图浮层关闭时同步调用 capture::cancel 释放几十 MB 的冻结帧内存
            if let Some(capture_window) = app.get_webview_window("capture") {
                let app_for_capture_close = app.handle().clone();
                capture_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        capture::cancel(&app_for_capture_close);
                    }
                });
            }

            // 注册全局快捷键：非法配置回落默认值，注册冲突只记录并提示前端，绝不导致启动崩溃死循环
            let config_dir = app.path().app_config_dir()?;
            std::fs::create_dir_all(&config_dir)?;
            let config_file = config_dir.join("hotkey.txt");
            let saved_hotkey = std::fs::read_to_string(&config_file).unwrap_or_default();
            let trimmed_hotkey = saved_hotkey.trim();

            let invalid_or_unsafe = trimmed_hotkey.is_empty()
                || HotkeySpec::parse(trimmed_hotkey).is_err()
                || (cfg!(target_os = "macos") && trimmed_hotkey == "Win+V");

            let hotkey_str = if invalid_or_unsafe {
                let default_hotkey = HotkeySpec::default_for_platform().to_string();
                let _ = std::fs::write(&config_file, &default_hotkey);
                default_hotkey
            } else {
                trimmed_hotkey.to_string()
            };

            let mut hotkey_warnings: Vec<String> = Vec::new();
            if let Err(error) = apply_hotkey(app.handle(), &hotkey_str) {
                let msg = format!("快捷面板热键 ({hotkey_str}) 注册失败：{error}，请在「设置 → 通用」重新绑定");
                clipboard::log_line(&format!("hotkey: {msg}"));
                hotkey_warnings.push(msg);
            }

            #[cfg(debug_assertions)]
            if std::env::var("XPASTE_DEBUG_CAPTURE").as_deref() == Ok("1") {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(2500));
                    tauri::async_runtime::spawn(async move { capture::start(&handle) });
                });
            }

            let capture_hotkey_file = config_dir.join("capture_hotkey.txt");
            let saved_capture_hotkey =
                std::fs::read_to_string(&capture_hotkey_file).unwrap_or_default();
            let capture_hotkey_str = {
                let trimmed = saved_capture_hotkey.trim();
                if trimmed.is_empty() || HotkeySpec::parse(trimmed).is_err() {
                    let default_hotkey = HotkeySpec::default_capture_for_platform().to_string();
                    let _ = std::fs::write(&capture_hotkey_file, &default_hotkey);
                    default_hotkey
                } else {
                    trimmed.to_string()
                }
            };

            if let Err(error) = apply_capture_hotkey(app.handle(), &capture_hotkey_str) {
                let msg = format!("截图快捷键 ({capture_hotkey_str}) 注册失败：{error}，请在「设置 → 通用」重新绑定");
                clipboard::log_line(&format!("hotkey: {msg}"));
                hotkey_warnings.push(msg);
            }

            if !hotkey_warnings.is_empty() {
                let handle = app.handle().clone();
                let combined = hotkey_warnings.join("；");
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                    let _ = tauri::Emitter::emit(&handle, "hotkey://warning", combined);
                });
            }

            // macOS 的 Dock 图标：默认隐藏，只留顶部菜单栏的状态项。
            //
            // 这对应 Windows 的 skipTaskbar——本应用是常驻托盘的剪贴板工具，
            // 常开的主窗口图标只会挤占 Dock。隐藏后入口仍有两个：菜单栏图标
            // （左键显示主窗口 / 右键菜单）和全局快捷键。设置页里可以改回来，
            // 配置落在 dock_icon.txt，改动即时生效。
            #[cfg(target_os = "macos")]
            {
                let dock_file = config_dir.join("dock_icon.txt");
                let dock_visible = std::fs::read_to_string(&dock_file)
                    .map(|value| value.trim() == "visible")
                    .unwrap_or(false);
                if let Err(error) = app.handle().set_dock_visibility(dock_visible) {
                    clipboard::log_line(&format!("dock: 设置 Dock 图标可见性失败: {error}"));
                }
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_history,
            search_history,
            get_history_page,
            set_clipboard,
            set_clipboard_and_paste,
            paste_text,
            copy_text,
            copy_secret_text,
            get_item_text,
            open_editor,
            close_editor,
            set_editor_sidebar,
            is_editor_visible,
            is_own_window_frontmost,
            get_clipboard_image,
            save_clipboard_text,
            save_clipboard_image,
            hide_popup,
            clear_history,
            list_history_by_date,
            search_history_by_date,
            get_cursor_position,
            get_hotkey,
            set_hotkey,
            get_capture_hotkey,
            set_capture_hotkey,
            capture::capture_frame,
            capture::capture_log,
            capture::capture_commit,
            capture::capture_commit_image,
            capture::capture_cancel,
            capture::check_screen_recording_permission,
            capture::request_screen_recording_permission,
            capture::open_screen_recording_settings,
            delete_history_item,
            delete_history_items,
            delete_history_by_format,
            delete_history_by_category,
            delete_history_by_date,
            get_format_stats,
            get_category_stats,
            toggle_favorite,
            remove_favorite,
            list_favorites,
            check_accessibility_permission,
            request_accessibility_permission,
            repair_accessibility_permission,
            open_accessibility_settings,
            get_dock_visible,
            set_dock_visible,
            sync_export_items,
            sync_import_items,
            lan_sync::lan_sync_configure,
            lan_sync::lan_sync_stop,
            lan_sync::lan_sync_peers,
            lan_sync::lan_sync_publish,
            lan_sync::lan_sync_take,
            lan_sync::lan_sync_error,
            lan_sync::lan_sync_probe,
            lan_sync::lan_sync_add_peer,
            lan_sync::lan_sync_remove_peer,
            lan_sync::lan_sync_local_addrs,
            lan_sync::lan_sync_diagnose,
            lan_sync::device_label
        ])
        .run(tauri::generate_context!());
    keyboard_hook::unregister_hotkey();
    result.expect("error while running tauri application");
}

#[cfg(test)]
mod hotkey_tests {
    use super::*;

    #[test]
    fn rejects_modifierless_or_invalid_hotkeys() {
        assert!(HotkeySpec::parse("").is_err());
        assert!(HotkeySpec::parse("V").is_err());
        assert!(HotkeySpec::parse("F1").is_err());
        assert!(HotkeySpec::parse("Ctrl+Space").is_err());
        assert!(HotkeySpec::parse("Ctrl+A+B").is_err());
    }

    #[test]
    fn parses_valid_hotkeys_and_normalizes() {
        let spec = HotkeySpec::parse("ctrl + shift + v").expect("合法快捷键");
        assert!(spec.ctrl && spec.shift && !spec.alt && !spec.meta);
        assert_eq!(spec.letter, 'V');
        assert_eq!(spec.canonical(), "Ctrl+Shift+V");
    }
}
