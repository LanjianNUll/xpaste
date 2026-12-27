#[cfg(target_os = "windows")]
use std::sync::{mpsc, Arc, Mutex, OnceLock};
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::GetCurrentThreadId;
#[cfg(target_os = "windows")]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LMENU, VK_LWIN, VK_MENU, VK_RMENU, VK_RWIN, VK_SHIFT,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

#[cfg(target_os = "windows")]
type HotkeyCallback = Arc<dyn Fn() + Send + Sync + 'static>;

/// `LLKHF_INJECTED`：忽略由 `SendInput` 合成的按键（如自动粘贴 Ctrl+V），避免钩子重入吞掉粘贴。
#[cfg(target_os = "windows")]
const LLKHF_INJECTED: u32 = 0x10;

/// 一条热键绑定：按 `slot` 区分归属（popup / capture），同槽位覆盖旧绑定。
#[cfg(target_os = "windows")]
struct Binding {
    slot: &'static str,
    callback: HotkeyCallback,
    key_code: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    key_down: bool,
    /// 松开 Win 键时补发无害空键，阻止弹出开始菜单。
    mask_win_on_release: bool,
    /// 松开 Alt 键时补发无害空键，阻止激活目标应用菜单栏（如 Alt+A 截图）。
    mask_alt_on_release: bool,
}

#[cfg(target_os = "windows")]
static HOOK_STATE: OnceLock<Mutex<Vec<Binding>>> = OnceLock::new();
#[cfg(target_os = "windows")]
static HOOK_THREAD_ID: OnceLock<Mutex<Option<u32>>> = OnceLock::new();

/// 发送无实际功能的虚拟键，避免 Win/Alt 组合键释放后弹出开始菜单或激活菜单栏。
#[cfg(target_os = "windows")]
fn mask_modifier_release() {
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
        // 忽略合成注入按键，防止自动粘贴 Ctrl+V 或 mask_modifier_release 触发自身热键
        if (kb_struct.flags.0 & LLKHF_INJECTED) != 0 {
            return CallNextHookEx(None, code, wparam, lparam);
        }

        let vk_code = kb_struct.vkCode;
        let message = wparam.0 as u32;
        let mut callback = None;
        let mut should_mask_modifier = false;
        let mut should_suppress = false;

        let is_key_up = message == WM_KEYUP || message == WM_SYSKEYUP;
        let is_key_down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
        let is_win_key = vk_code == VK_LWIN.0 as u32 || vk_code == VK_RWIN.0 as u32;
        let is_alt_key = vk_code == VK_MENU.0 as u32
            || vk_code == VK_LMENU.0 as u32
            || vk_code == VK_RMENU.0 as u32;

        if let Some(state_mutex) = HOOK_STATE.get() {
            if let Ok(mut bindings) = state_mutex.lock() {
                if is_win_key && is_key_up {
                    for binding in bindings.iter_mut() {
                        if binding.mask_win_on_release {
                            binding.mask_win_on_release = false;
                            should_mask_modifier = true;
                        }
                    }
                } else if is_alt_key && is_key_up {
                    for binding in bindings.iter_mut() {
                        if binding.mask_alt_on_release {
                            binding.mask_alt_on_release = false;
                            should_mask_modifier = true;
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
                    let ctrl_pressed = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    let alt_pressed = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                    let shift_pressed = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    let win_pressed = (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0;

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
                                binding.mask_alt_on_release = binding.alt;
                                callback = Some(binding.callback.clone());
                            }
                            break;
                        }
                    }
                }
            }
        }

        // 必须在状态锁释放后发送输入并执行回调，防止钩子重入造成死锁。
        if should_mask_modifier {
            mask_modifier_release();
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

/// 在独立 OS 线程上安装低级键盘钩子，避免主 GUI 线程短暂卡顿超过 Windows
/// LowLevelHooksTimeout（300ms）导致系统静默卸载热键。
#[cfg(target_os = "windows")]
fn ensure_hook_thread() -> Result<(), String> {
    let slot = HOOK_THREAD_ID.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .map_err(|_| "键盘钩子状态锁异常".to_string())?;
    if guard.is_some() {
        return Ok(());
    }

    let (tx, rx) = mpsc::channel::<Result<u32, String>>();
    std::thread::Builder::new()
        .name("xpaste-keyboard-hook".into())
        .spawn(move || unsafe {
            let thread_id = GetCurrentThreadId();
            let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0) {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Err(format!("设置键盘钩子失败: {e}")));
                    return;
                }
            };
            let _ = tx.send(Ok(thread_id));

            let mut msg = MSG::default();
            loop {
                let res = GetMessageW(&mut msg, None, 0, 0);
                if res.0 <= 0 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = UnhookWindowsHookEx(HHOOK(hook.0));
            if let Some(tid_slot) = HOOK_THREAD_ID.get() {
                if let Ok(mut guard) = tid_slot.lock() {
                    if *guard == Some(thread_id) {
                        *guard = None;
                    }
                }
            }
        })
        .map_err(|e| format!("启动键盘钩子线程失败: {e}"))?;

    let thread_id = rx
        .recv()
        .map_err(|_| "键盘钩子线程初始化中断".to_string())??;
    *guard = Some(thread_id);
    Ok(())
}

/// 注册（或覆盖）某个槽位的全局热键。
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
    let callback: HotkeyCallback = Arc::new(callback);
    let bindings = HOOK_STATE.get_or_init(|| Mutex::new(Vec::new()));

    {
        let mut guard = bindings
            .lock()
            .map_err(|_| "快捷键状态更新失败".to_string())?;
        // 禁止两个不同功能槽位绑定完全相同的组合键
        if guard.iter().any(|item| {
            item.slot != slot
                && item.key_code == key_code
                && item.ctrl == ctrl
                && item.alt == alt
                && item.shift == shift
                && item.win == win
        }) {
            return Err("该快捷键已被另一项功能占用，请换一个组合键".to_string());
        }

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
            mask_alt_on_release: false,
        };
        match guard.iter_mut().find(|item| item.slot == slot) {
            Some(existing) => *existing = binding,
            None => guard.push(binding),
        }
    }

    ensure_hook_thread()
}

#[cfg(target_os = "windows")]
pub fn unregister_hotkey() {
    if let Some(slot) = HOOK_THREAD_ID.get() {
        if let Ok(mut guard) = slot.lock() {
            if let Some(thread_id) = guard.take() {
                unsafe {
                    let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn unregister_hotkey() {}
