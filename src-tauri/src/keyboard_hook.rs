#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

#[cfg(target_os = "windows")]
type HotkeyCallback = Arc<dyn Fn() + Send + Sync + 'static>;

/// 一条热键绑定。
///
/// 钩子只有一个，但热键有多条（唤起面板、截图……），所以状态从"单个结构体"
/// 换成"一组绑定"，按 `slot` 区分归属：同一个槽位重复注册会覆盖旧绑定，
/// 不同槽位互不影响。
#[cfg(target_os = "windows")]
struct Binding {
    /// 绑定归属的槽位名，注册时按它覆盖旧绑定。
    slot: &'static str,
    callback: HotkeyCallback,
    key_code: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    /// 主键当前是否已按下：用于只在按下那一刻触发一次回调。
    key_down: bool,
    /// 松开 Win 键时是否要补发一个空键，避免弹出开始菜单。
    mask_win_on_release: bool,
}

// 使用 OnceLock 来存储全局状态
#[cfg(target_os = "windows")]
static HOOK_STATE: OnceLock<Mutex<Vec<Binding>>> = OnceLock::new();
#[cfg(target_os = "windows")]
static HOOK_HANDLE: OnceLock<Mutex<Option<isize>>> = OnceLock::new();

/// 发送无实际功能的虚拟键，避免 Win 组合键释放后弹出开始菜单。
#[cfg(target_os = "windows")]
fn mask_windows_key() {
    const VK_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0x07);
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MASK,
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MASK,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        },
    ];

    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let kb_struct = *(lparam.0 as *const KBDLLHOOKSTRUCT);
        let vk_code = kb_struct.vkCode;
        let message = wparam.0 as u32;
        let mut callback = None;
        let mut should_mask_windows_key = false;
        let mut should_suppress = false;

        let is_key_up = message == WM_KEYUP || message == WM_SYSKEYUP;
        let is_key_down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
        let is_win_key = vk_code == VK_LWIN.0 as u32 || vk_code == VK_RWIN.0 as u32;

        if let Some(state_mutex) = HOOK_STATE.get() {
            if let Ok(mut bindings) = state_mutex.lock() {
                if is_win_key && is_key_up {
                    // 只要有一条绑定刚吃掉过 Win 组合键，就补发空键把开始菜单压下去。
                    for binding in bindings.iter_mut() {
                        if binding.mask_win_on_release {
                            binding.mask_win_on_release = false;
                            should_mask_windows_key = true;
                        }
                    }
                } else if is_key_up {
                    for binding in bindings.iter_mut() {
                        if binding.key_code == vk_code && binding.key_down {
                            binding.key_down = false;
                            should_suppress = true;
                        }
                    }
                } else if is_key_down {
                    // 检查修饰键状态
                    let ctrl_pressed = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    let alt_pressed = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                    let shift_pressed = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    let win_pressed = (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0;

                    // 逐条比对：多条绑定里可能只有一条的修饰键组合对得上。
                    for binding in bindings.iter_mut() {
                        if binding.key_code == vk_code
                            && ctrl_pressed == binding.ctrl
                            && alt_pressed == binding.alt
                            && shift_pressed == binding.shift
                            && win_pressed == binding.win
                        {
                            should_suppress = true;
                            if !binding.key_down {
                                binding.key_down = true;
                                binding.mask_win_on_release = binding.win;
                                callback = Some(binding.callback.clone());
                            }
                        }
                    }
                }
            }
        }

        // 必须在状态锁释放后发送输入并执行回调，防止钩子重入造成死锁。
        if should_mask_windows_key {
            mask_windows_key();
        }
        if let Some(callback) = callback {
            callback();
        }
        if should_suppress {
            return LRESULT(1);
        }
    }

    CallNextHookEx(None, code, wparam, lparam)
}

/// 注册（或覆盖）某个槽位的全局热键。
///
/// `slot` 用来区分不同功能的热键：同一槽位重复注册会替换掉旧绑定，
/// 不同槽位可以共存。底层钩子只需要装一次。
#[cfg(target_os = "windows")]
pub fn register_hotkey<F>(
    slot: &'static str,
    key_code: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    callback: F,
) -> Result<(), String>
where
    F: Fn() + Send + Sync + 'static,
{
    unsafe {
        let callback: HotkeyCallback = Arc::new(callback);
        let bindings = HOOK_STATE.get_or_init(|| Mutex::new(Vec::new()));

        {
            let mut guard = bindings
                .lock()
                .map_err(|_| "快捷键状态更新失败".to_string())?;
            let binding = Binding {
                slot,
                callback,
                key_code,
                ctrl,
                alt,
                shift,
                win,
                key_down: false,
                mask_win_on_release: false,
            };
            match guard.iter_mut().find(|item| item.slot == slot) {
                Some(existing) => *existing = binding,
                None => guard.push(binding),
            }
        }

        // 钩子已经装过就直接返回：换绑只需要改状态，重装钩子反而有一瞬间空窗。
        let already_installed = HOOK_HANDLE
            .get()
            .and_then(|handle| handle.lock().ok())
            .and_then(|handle| *handle)
            .is_some();
        if already_installed {
            return Ok(());
        }

        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0)
            .map_err(|e| format!("设置键盘钩子失败: {}", e))?;

        // 存储钩子句柄
        let hook_handle = hook.0 as isize;
        HOOK_HANDLE
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap()
            .replace(hook_handle);

        Ok(())
    }
}

#[cfg(target_os = "windows")]
pub fn unregister_hotkey() {
    unsafe {
        if let Some(handle_mutex) = HOOK_HANDLE.get() {
            if let Ok(mut handle_opt) = handle_mutex.lock() {
                if let Some(handle) = handle_opt.take() {
                    let hhook = HHOOK(handle as *mut _);
                    let _ = UnhookWindowsHookEx(hhook);
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn unregister_hotkey() {}
