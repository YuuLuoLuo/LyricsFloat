//! 窗口视觉效果：磨砂玻璃 + 圆角裁剪 + 深色标题栏模式。
//!
//! 为什么不用 window-vibrancy：它调的 `ACCENT_ENABLE_ACRYLICBLURBEHIND` 在
//! Win11 22H2 之后由 DWM 接管，会跟随系统主题取色。系统是浅色主题时，
//! 亚克力会被画成一片偏白的灰 —— 这正是"磨砂变白底"的根因。
//!
//! 这里自己调 `SetWindowCompositionAttribute`，把深色调直接塞进
//! GradientColor，同时给窗口打上 `DWMWA_USE_IMMERSIVE_DARK_MODE`，
//! 让系统按深色主题渲染背板。
//!
//! 圆角由**窗口区域**（SetWindowRgn）裁出来，而不是 DWM 的
//! `DWMWA_WINDOW_CORNER_PREFERENCE`：
//! - DWM 画窗口级圆角时会给窗口配一层投影，静止态（全透明）时那层阴影
//!   浮在桌面上 ——「没有边框却有一圈暗影」就是它；
//! - 窗口一旦有了区域，DWM 就不再投影，也不再画框架（顺便消掉了
//!   偶尔冒出来的标题文字）；
//! - 亚克力背板跟着窗口区域一起被裁，四角不会出现对不齐的直角。

use std::sync::atomic::{AtomicU8, Ordering};

use tauri::WebviewWindow;

/// 词板窗口期望的 alpha（255 = 完全不透明）。游戏模式的「词板不透明度」写这里。
///
/// 为什么要一个全局量：`WS_EX_LAYERED` 的 alpha 会被 tao 的样式重写、被
/// `set_ex_transparent` 的 255 兜底覆盖，散在各处写一遍就会被抹掉。
/// 统一存这里，谁动样式谁按这个值兜底。
static BOARD_ALPHA: AtomicU8 = AtomicU8::new(255);

/// 设置整窗 alpha（1~255）。游戏模式用，**绝不允许传 0** ——
/// layered 窗口 alpha=0 就是整窗不合成，词板会彻底消失（踩过一次）。
pub fn set_board_alpha(win: &WebviewWindow, alpha: u8) {
    let a = alpha.max(1);
    BOARD_ALPHA.store(a, Ordering::Relaxed);
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::apply_alpha(hwnd, a);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

/// 圆角半径（逻辑像素）。对齐 Win11 默认的 8px 观感。
const CORNER_RADIUS: f64 = 8.0;

pub fn enable_glass(win: &WebviewWindow, tint: u32) {
    #[cfg(target_os = "windows")]
    {
        let Some(hwnd) = hwnd_of(win) else { return };
        imp::set_dark_mode(hwnd);
        imp::set_accent(hwnd, imp::ACCENT_ACRYLIC, tint);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (win, tint);
    }
}

pub fn disable_glass(win: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::set_accent(hwnd, imp::ACCENT_NONE, 0);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

/// WebView2 默认背景是白色。透明窗口里如果不显式把它设成全透明，
/// 整块窗口就是一片白 —— 这正是"磨砂变成白底"的元凶。
pub fn set_transparent_background(win: &WebviewWindow) {
    let _ = win.set_background_color(Some(tauri::window::Color(0, 0, 0, 0)));
}

/// 窗口圆角偏好。交给 DWM 会附带投影，所以词板一律传 false，
/// 真正的圆角由 `apply_round_region` 用窗口区域裁出来。
pub fn set_system_corner(win: &WebviewWindow, round: bool) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::set_corner_preference(hwnd, round);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (win, round);
    }
}

/// 按圆角矩形裁剪窗口（尺寸取窗口当前大小）。
pub fn apply_round_region(win: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::set_round_region(hwnd, CORNER_RADIUS);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

/// 去掉 DWM 的 1px 窗口边框（跟随强调色的细线）。
pub fn strip_window_border(win: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::strip_border(hwnd);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

/// 设置窗：确保它从启动起就有标准任务栏窗口需要的样式位
/// （`WS_EX_APPWINDOW`、`WS_MINIMIZEBOX`，去掉 `WS_EX_TOOLWINDOW`）。
/// tao 在 show / 改样式时会整份重写，所以切开/关闭后都要补一遍。
pub fn ensure_settings_style(win: &WebviewWindow) -> bool {
    #[cfg(target_os = "windows")]
    {
        return hwnd_of(win)
            .map(imp::ensure_app_window)
            .unwrap_or(false);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
        false
    }
}

/// 把 `WS_CAPTION` 一族从窗口样式里彻底摘掉，返回是否真的动过样式。
///
/// tao 造无边框窗口时，只把 `WS_CAPTION` 从 `AdjustWindowRectEx` 用的那份样式里
/// 去掉，真正写进 `GWL_STYLE` 的**始终带着** `WS_CAPTION | WS_SYSMENU`。
/// 平时看不出问题（窗口全透明），但只要 tao 因为某个标志变化——
/// `set_ignore_cursor_events`（悬停进出必调）、`set_always_on_top`、`show` 等——
/// 把整份样式 `SetWindowLongW` 重写一遍再 `SWP_FRAMECHANGED`，
/// DWM 就会按「这是一个带标题栏的窗口」重新算一遍非客户区：
/// 屏幕上闪出一条浅色标题栏，右边还带着最小化 / 关闭按钮，歌词被往下挤。
/// 这就是"偶现的标题栏"。
pub fn strip_caption(win: &WebviewWindow, keep_min: bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        return hwnd_of(win)
            .map(|h| imp::strip_caption(h, keep_min))
            .unwrap_or(false);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let (_, _) = (win, keep_min);
        false
    }
}

/// 自己管鼠标穿透，不用 tao 的 `set_ignore_cursor_events`。
///
/// 穿透只需要扩展样式里的 `WS_EX_TRANSPARENT`：命中测试当场生效，不必重算框架。
/// 而 tao 的版本每调一次都要重写整份窗口样式 + `SWP_FRAMECHANGED` ——
/// 悬停进出各一次，正好是最频繁触发上面那条标题栏的动作。
/// 只切点击穿透，**不动窗口透明度**。
///
/// 这里踩过一次大坑：曾经以为「静止态隐形」是靠 `WS_EX_LAYERED` 不给 alpha，
/// 于是顺手调 `SetLayeredWindowAttributes(alpha = 0)`，结果整个窗口（连歌词一起）
/// 变成全透明 —— 词板再也不显示，只在 tao 重写样式的那一瞬闪一下。
///
/// 实际情况是：窗口**始终可见**，歌词一直画着；"静止态不显形"只是前端把玻璃背景
/// 的 CSS opacity 归零而已。窗口层面的隐形只有「无播放时关闭词板」的 `hide()`。
/// 所以这里只碰 `WS_EX_TRANSPARENT`（穿透），并顺手把 alpha 保证为 255，
/// 免得历史版本留下的 0 继续生效。
pub fn set_click_through(win: &WebviewWindow, on: bool) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::set_ex_transparent(hwnd, on);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (win, on);
    }
}

/// 一次性「移动 + 改尺寸 + 抬到最顶层 + 显示」。
///
/// 任务栏歌词窗口必须走这条路，不能用 tao 的 `set_position` / `set_size` / `show`：
/// 那三个每次都会用 `SetWindowLongW` 整份重写样式位，diff 里没有 `WS_EX_TOPMOST`
/// 时就把置顶抹掉 —— 窗口于是沉到任务栏下面，透过亚克力只能看到一层模糊的字；
/// 而且 WebView2 判定窗口被遮挡后会停掉页面里的定时器，歌词就永远停在那一句。
///
/// `WS_EX_TOPMOST` 只有 `SetWindowPos(HWND_TOPMOST)` 能可靠设置，所以位置、尺寸、
/// 层级一次做完，顺便 `SWP_NOACTIVATE` 保证不抢焦点。
///
/// 坐标一律是**物理像素**（调用方自己按 scale_factor 换算）。
#[allow(dead_code)]
pub fn place_topmost(win: &WebviewWindow, x: i32, y: i32, w: i32, h: i32) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::place_topmost(hwnd, x, y, w, h);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (win, x, y, w, h);
    }
}

/// 置顶位的开关。设置窗在前台时要把词板降下来，
/// 否则词板画在设置上面、点击却落到设置里（命中顺序和看到的顺序不一致）。
///
/// `below`：降下来时要排在哪个窗口**后面**。`SetWindowPos(HWND_NOTOPMOST)`
/// 会把窗口放到所有非置顶窗口的最前面 —— 正好又压到设置窗上，所以取消置顶后
/// 还要显式插到设置窗下面。
pub fn set_topmost(win: &WebviewWindow, on: bool, below: Option<&WebviewWindow>) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::set_topmost(hwnd, on, below.and_then(hwnd_of));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (win, on, below);
    }
}

/// 只把窗口重新抬到最顶层，不动位置尺寸、不抢焦点。
///
/// 任务栏（`Shell_TrayWnd`）自己就是 TOPMOST，用户点它一下，资源管理器会把它
/// 抬到最顶层带里、排到我们前面 —— 表现就是「一点任务栏，歌词就沉到下面去了」。
/// 所以要定期重贴一次，让歌词始终压在任务栏上。
#[allow(dead_code)]
pub fn topmost_only(win: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::topmost_only(hwnd);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

/// 子类化窗口过程，接管 `WM_NCCALCSIZE`：整窗都算客户区，非客户区永远为 0。
///
/// 这是"标题栏帧"的终极解法 —— 不管 WS_CAPTION 被谁（tao 的样式重写、
/// DWM 的帧缓存）塞回来，非客户区不存在，DWM 就没有地方画标题栏/边框。
/// 光靠 strip_caption 摘样式位不够：帧画出来之后样式位是干净的，
/// 轮询没有变化可清、不触发框架重算，帧就一直留到下次 resize。
/// `keep_open = true` 时同时吞掉 `WM_SYSCOMMAND / SC_CLOSE`：
/// 词板窗口必须常驻，Alt+F4 / 系统菜单关闭都不能把它销毁（销毁后没有重建路径，
/// 只能重启软件）。拦截放在子类里，tao 的 `CloseRequested` 都收不到。
pub fn subclass_frameless(win: &WebviewWindow, keep_open: bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        return hwnd_of(win)
            .map(|h| imp::subclass_frameless(h, keep_open))
            .unwrap_or(false);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (win, keep_open);
        false
    }
}

/// 把整窗交给 DWM 当客户区（`MARGINS { -1 }`）。
///
/// 样式位摘干净 + `WM_NCCALCSIZE` 归零之后，正常不会有标题栏；但**窗口创建那一
/// 刻的帧**是 DWM 按当时的样式画的（那时 tao 还带着 WS_CAPTION、非客户区也还没
/// 归零），帧一旦缓存下来，之后样式位再干净也不会自动重画 —— 任务栏上就留着一条
/// 白底标题栏，PrintWindow 抓不到它、样式位查出来也是干净的，特别难查。
/// 明确告诉 DWM"整窗都是客户区"，它的标题栏渲染路径就彻底关掉了。
#[allow(dead_code)]
pub fn dwm_frameless(win: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::dwm_frameless(hwnd);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

/// 把窗口抬到最前并抢焦点。设置窗被别的窗口压住（或最小化）时，
/// 托盘点一下应该真的"叫出来"，而不是只让它在后面闪一下。
pub fn bring_to_front(win: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::bring_to_front(hwnd);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

/// 直接 `ShowWindow(SW_HIDE)`。
///
/// tao 的 `hide()` 在少数情况下不生效（窗口处于拖动/尺寸循环，或者它认为
/// 已经不可见就不动手）。设置窗的关闭按钮走这里兜底，别让用户点了没反应。
pub fn force_hide(win: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                );
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

/// 窗口现在是不是前台（顶层窗口就是它）
pub fn is_foreground(win: &WebviewWindow) -> bool {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            return imp::is_foreground(hwnd);
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
        false
    }
}

/// 最小化到任务栏。
///
/// 直接调 tao 的 `minimize()` 在本机表现是"窗口没了"：设置窗是
/// `decorations: false` + 透明，`strip_caption` 又把 `WS_SYSMENU` 摘掉，
/// 任务栏那边就不给我们留按钮了。所以这里先把它要的两位补上
/// （`WS_MINIMIZEBOX` 才能被最小化、`WS_EX_APPWINDOW` 才会生成任务栏按钮），
/// 再 `SW_MINIMIZE`。
pub fn minimize_to_taskbar(win: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        if let Some(hwnd) = hwnd_of(win) {
            imp::minimize_to_taskbar(hwnd);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = win;
    }
}

#[cfg(target_os = "windows")]
fn hwnd_of(win: &WebviewWindow) -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::HWND;
    let raw = win.hwnd().ok()?.0 as isize;
    if raw == 0 {
        return None;
    }
    Some(HWND(raw as *mut core::ffi::c_void))
}

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{BOOL, HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, SetWindowRgn};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, GetWindowRect, SetWindowLongW, SetWindowPos, GWL_EXSTYLE, GWL_STYLE,
        HWND_TOP, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER,
        SWP_SHOWWINDOW, WS_BORDER,
        WS_CAPTION, WS_DLGFRAME, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_LAYERED,
        WS_EX_STATICEDGE, WS_EX_TRANSPARENT, WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
        WS_SYSMENU, WS_THICKFRAME,
    };

    pub const ACCENT_NONE: u32 = 0;
    pub const ACCENT_ACRYLIC: u32 = 4;

    /// 移动 + 改尺寸 + 置顶 + 显示，一次 SetWindowPos 做完。
    #[allow(dead_code)]
pub fn place_topmost(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                w.max(1),
                h.max(1),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    /// 抬到最前 + 抢焦点；最小化状态先还原。
    ///
    /// `SetForegroundWindow` 在后台进程上调会被系统拦（只闪任务栏），
    /// 但从托盘点击进来的这一下算用户输入，允许通过；再配一次
    /// `BringWindowToTop` 兜住"窗口在前台但被同类窗口压住"的情况。
    ///
    /// 另加两处兜底：
    /// - 先 `HWND_TOPMOST` 再立刻 `HWND_NOTOPMOST`：即使设置窗已经被别的
    ///   普通/置顶窗口压在后面，也能重新排到非置顶窗口最前，且最终不置顶；
    /// - 前台锁定时 `AttachThreadInput` 到当前前台线程再 `SetForegroundWindow`，
    ///   避免后台进程调用只闪任务栏、窗口留在后面。
    pub fn bring_to_front(hwnd: HWND) {
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
            IsWindowVisible, SetForegroundWindow, ShowWindow, HWND_NOTOPMOST, HWND_TOPMOST,
            SW_RESTORE, SW_SHOW,
        };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let cur = GetCurrentThreadId();
            let fg = GetForegroundWindow();
            let fg_tid = if fg.0.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, None)
            };
            let attached =
                fg_tid != 0 && fg_tid != cur && AttachThreadInput(cur, fg_tid, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(cur, fg_tid, false);
            }
        }
    }

    /// 现在是不是前台
    pub fn is_foreground(hwnd: HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetForegroundWindow, GA_ROOT};
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return false;
            }
            let target = GetAncestor(hwnd, GA_ROOT);
            let target = if target.0.is_null() { hwnd } else { target };
            fg == target || GetAncestor(fg, GA_ROOT) == target
        }
    }

    /// 最小化到任务栏：补齐任务栏按钮需要的两位，再 SW_MINIMIZE
    pub fn minimize_to_taskbar(hwnd: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::{
            ShowWindow, GWL_EXSTYLE, GWL_STYLE, SW_MINIMIZE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
            WS_MINIMIZEBOX,
        };
        unsafe {
            // 摘掉 TOOLWINDOW / 加上 APPWINDOW：这样任务栏一定会有我们的按钮
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let next_ex =
                (ex & !WS_EX_TOOLWINDOW.0) | WS_EX_APPWINDOW.0;
            if next_ex != ex {
                SetWindowLongW(hwnd, GWL_EXSTYLE, next_ex as i32);
            }
            // 没有 MINIMIZEBOX 的窗口，任务栏按钮和系统菜单里的"最小化"都是灰的
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if style & WS_MINIMIZEBOX.0 == 0 {
                SetWindowLongW(hwnd, GWL_STYLE, (style | WS_MINIMIZEBOX.0) as i32);
            }
            crate::logbuf::info(&format!(
                "设置窗最小化：style=0x{style:08x} ex=0x{ex:08x}"
            ));
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }

    /// 置顶位开关（不进 TOPMOST 带，但排到同级最前）
    pub fn set_topmost(hwnd: HWND, on: bool, below: Option<HWND>) {
        use windows::Win32::UI::WindowsAndMessaging::{HWND_NOTOPMOST, SWP_NOACTIVATE};
        unsafe {
            if on {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            } else {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                if let Some(b) = below {
                    // 插到 b 后面：b 在 z-order 中先于 hwnd，即 hwnd 压在 b 下
                    let _ = SetWindowPos(
                        hwnd,
                        b,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    /// 激活/还原设置窗时把它抬到非置顶窗口最前（不改焦点、不改置顶状态）。
    pub fn raise_top(hwnd: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE;
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// 设置窗从启动起就按标准任务栏窗口处理：始终带 APPWINDOW、MINIMIZEBOX。
    /// 以前这两项只在点最小化时才补，正常显示/任务栏切换时窗口缺少标准样式位。
    pub fn ensure_app_window(hwnd: HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{
            WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
        };
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let next_style = style | WS_MINIMIZEBOX.0;
            let next_ex = (ex & !WS_EX_TOOLWINDOW.0) | WS_EX_APPWINDOW.0;
            if next_style == style && next_ex == ex {
                return false;
            }
            SetWindowLongW(hwnd, GWL_STYLE, next_style as i32);
            SetWindowLongW(hwnd, GWL_EXSTYLE, next_ex as i32);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            true
        }
    }

    /// 只重贴置顶层，位置尺寸都不动。
    #[allow(dead_code)]
pub fn topmost_only(hwnd: HWND) {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }

    #[repr(C)]
    struct CompositionAttribData {
        attrib: u32,
        data: *mut c_void,
        size: usize,
    }

    type SetWindowCompositionAttributeFn =
        unsafe extern "system" fn(HWND, *mut CompositionAttribData) -> BOOL;

    /// WCA_ACCENT_POLICY
    const WCA_ACCENT_POLICY: u32 = 19;

    /// DWMWA_USE_IMMERSIVE_DARK_MODE
    const DWMWA_USE_IMMERSIVE_DARK_MODE: i32 = 20;
    /// DWMWA_WINDOW_CORNER_PREFERENCE
    const DWMWA_WINDOW_CORNER_PREFERENCE: i32 = 33;
    /// DWMWA_BORDER_COLOR
    const DWMWA_BORDER_COLOR: i32 = 34;
    const DWMWCP_ROUND: i32 = 2;
    const DWMWCP_DONOTROUND: i32 = 1;
    /// DWMWA_COLOR_NONE：把这个值塞给 BORDER_COLOR 就是"不要画边框"
    const DWMWA_COLOR_NONE: i32 = 0xFFFF_FFFEu32 as i32;

    fn sca() -> Option<SetWindowCompositionAttributeFn> {
        static FN: OnceLock<Option<SetWindowCompositionAttributeFn>> = OnceLock::new();
        *FN.get_or_init(|| unsafe {
            let module = GetModuleHandleW(PCWSTR::null()).ok()?;
            let name = windows::core::s!("SetWindowCompositionAttribute");
            let ptr = GetProcAddress(module, name)?;
            Some(std::mem::transmute(ptr))
        })
    }

    pub fn set_accent(hwnd: HWND, state: u32, gradient: u32) {
        let Some(f) = sca() else { return };
        let mut policy = AccentPolicy {
            state,
            flags: 2,
            gradient_color: gradient,
            animation_id: 0,
        };
        let mut data = CompositionAttribData {
            attrib: WCA_ACCENT_POLICY,
            data: &mut policy as *mut _ as *mut c_void,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        unsafe {
            let _ = f(hwnd, &mut data);
        }
    }

    fn dwm_set(hwnd: HWND, attr: i32, value: &i32) {
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(attr),
                value as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }

    pub fn set_dark_mode(hwnd: HWND) {
        let on: i32 = 1;
        dwm_set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on);
    }

    pub fn set_corner_preference(hwnd: HWND, round: bool) {
        let v: i32 = if round { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
        dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &v);
    }

    /// Win11 会给每个顶层窗口描 1px 边框（跟随强调色的细线）。
    /// 词板静止时是 100% 透明的，这条线就成了"不悬停也能看见的边框"。
    pub fn strip_border(hwnd: HWND) {
        dwm_set(hwnd, DWMWA_BORDER_COLOR, &DWMWA_COLOR_NONE);
    }

    /// 把窗口裁成圆角矩形。
    ///
    /// 半径按真实 DPI 换算成物理像素：`win.scale_factor()` 在部分 DPI
    /// 组合下给 1.0，而 WebView2 实际按 1.5 渲染，直接乘它会裁歪，
    /// 所以这里问系统要 `GetDpiForWindow`。
    pub fn set_round_region(hwnd: HWND, radius_logical: f64) {
        unsafe {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return;
            }
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            if w <= 0 || h <= 0 {
                return;
            }
            let dpi = GetDpiForWindow(hwnd) as f64;
            let scale = if dpi > 0.0 { dpi / 96.0 } else { 1.0 };
            let r = (radius_logical * scale).round().max(1.0) as i32;
            // CreateRoundRectRgn 收的是椭圆宽高，也就是直径
            let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r * 2, r * 2);
            if rgn.is_invalid() {
                return;
            }
            // SetWindowRgn 成功后区域归系统所有，不能再删
            if SetWindowRgn(hwnd, rgn, true) == 0 {
                let _ = DeleteObject(rgn);
            }
        }
    }

    /// 摘掉标题栏样式。只在样式真的变了的时候才写一次，
    /// 轮询里反复调用不会一直触发 SetWindowPos。
    pub fn strip_caption(hwnd: HWND, keep_min: bool) -> bool {
        // 这几个位一起摘：CAPTION 本身包含 BORDER | DLGFRAME，
        // 单独留着任何一个，DWM 都还会认为"这是个有边框的窗口"
        let mut drop = WS_CAPTION.0
            | WS_SYSMENU.0
            | WS_THICKFRAME.0
            | WS_MAXIMIZEBOX.0
            | WS_DLGFRAME.0
            | WS_BORDER.0;
        // 设置页要保留最小化位：任务栏点一下就能收起。
        // 摘掉 WS_MINIMIZEBOX 后，任务栏按钮点了不会有任何反应 —— 用户以为卡住了。
        if !keep_min {
            drop |= WS_MINIMIZEBOX.0;
        }
        let drop_ex = WS_EX_WINDOWEDGE.0
            | WS_EX_DLGMODALFRAME.0
            | WS_EX_CLIENTEDGE.0
            | WS_EX_STATICEDGE.0;

        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let next_style = style & !drop;
            let next_ex = ex & !drop_ex;
            if next_style == style && next_ex == ex {
                return false;
            }
            SetWindowLongW(hwnd, GWL_STYLE, next_style as i32);
            SetWindowLongW(hwnd, GWL_EXSTYLE, next_ex as i32);
            // 非客户区变了，必须重算一次框架，否则那块区域还会留在屏幕上
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            true
        }
    }

    /// 只动扩展样式：加/减 `WS_EX_TRANSPARENT`（附带 `WS_EX_LAYERED`，
    /// 与 tao 的做法保持一致），不碰 GWL_STYLE，也就不会触发框架重算。
    ///
    /// **绝不按状态设 alpha**：窗口要一直可见，歌词才画得出来。这里只做一件事 ——
    /// 带 `WS_EX_LAYERED` 时把 alpha 兜底成 255，防止被历史版本或系统写成 0，
    /// 那样整窗不合成、词板就彻底看不见了。稳态下是"读一次、比一下"，不写。
    pub fn set_ex_transparent(hwnd: HWND, on: bool) {
        use windows::Win32::Foundation::COLORREF;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetLayeredWindowAttributes, SetLayeredWindowAttributes, GWL_EXSTYLE, LWA_ALPHA,
        };

        unsafe {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let want = super::BOARD_ALPHA.load(std::sync::atomic::Ordering::Relaxed);
            // 半透明（游戏模式）时 LAYERED 必须留着：alpha 只有 layered 窗口才生效。
            // 不透明时照旧摘掉，回到普通窗口的渲染路径。
            let next = if on {
                ex | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0
            } else if want < 255 {
                ex & !WS_EX_TRANSPARENT.0
            } else {
                ex & !(WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0)
            };
            if next != ex {
                SetWindowLongW(hwnd, GWL_EXSTYLE, next as i32);
                // 扩展样式不影响框架，只要让系统重新算一次命中测试
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }

            // 带 LAYERED 就必须有 alpha，否则 DWM 按 0 合成 —— 整窗连歌词一起消失。
            if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0) == 0 {
                return;
            }
            let mut alpha: u8 = 0;
            let mut flags = LWA_ALPHA;
            let ok = GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags));
            if ok.is_err() || alpha != want {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), want, LWA_ALPHA);
            }
        }
    }

    /// 直接把窗口设成指定 alpha。没有 `WS_EX_LAYERED` 就先补上。
    pub fn apply_alpha(hwnd: HWND, alpha: u8) {
        use windows::Win32::Foundation::COLORREF;
        use windows::Win32::UI::WindowsAndMessaging::{
            SetLayeredWindowAttributes, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED,
        };

        unsafe {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex & WS_EX_LAYERED.0) == 0 {
                // 恢复不透明时不要去加 LAYERED：走普通窗口的渲染路径最省事，
                // 只有真要半透明才补这个样式位
                if alpha >= 255 {
                    return;
                }
                SetWindowLongW(hwnd, GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as i32);
            }
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha.max(1), LWA_ALPHA);
        }
    }

    /// 子类化标识："LYRB"
    const SUBCLASS_ID: usize = 0x4C59_5242;

    /// 窗口过程：拦截所有非客户区消息，整窗即客户区。
    /// 其余消息原样走默认处理，不动 tao / WebView2 的任何逻辑。
    unsafe extern "system" fn frameless_proc(
        hwnd: HWND,
        msg: u32,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
        uid: usize,
        _ref: usize,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::Shell::DefSubclassProc;
        use windows::Win32::UI::WindowsAndMessaging::{
            SetForegroundWindow, WM_ACTIVATE, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST,
            WM_NCPAINT, WM_SYSCOMMAND,
        };

        match msg {
            // 常驻窗口（词板）：Alt+F4 / 系统菜单的「关闭」是 WM_SYSCOMMAND + SC_CLOSE，
            // 直接吞掉，不交给 tao，更不会走到 DestroyWindow。
            WM_SYSCOMMAND if uid != 0 && (wparam.0 & 0xFFF0) == 0xF060 => return LRESULT(0),
            // 设置窗从任务栏还原（SC_RESTORE）：默认处理完成后显式抬到同级最前，
            // 避免还原后仍被其他窗口压住。
            WM_SYSCOMMAND if uid == 0 && (wparam.0 & 0xFFF0) == 0xF120 => {
                let r = DefSubclassProc(hwnd, msg, wparam, lparam);
                raise_top(hwnd);
                let _ = SetForegroundWindow(hwnd);
                return r;
            }
            // 设置窗被激活（点击窗口 / 任务栏切换）：确保排到非置顶窗口最前。
            // 词板（uid != 0）不做这个，它的层级由悬停线程专门管理。
            WM_ACTIVATE if uid == 0 => {
                if (wparam.0 & 0xFFFF) != 0 {
                    raise_top(hwnd);
                }
            }
            // 整窗都是客户区：没有非客户区，DWM 无处画标题栏/边框
            WM_NCCALCSIZE => return LRESULT(0),
            // 窗口激活/失活时，DefWindowProc 会重画标题栏（激活色/失活色）。
            // 返回 TRUE = "我处理了"，阻止默认的标题栏重绘。
            WM_NCACTIVATE => return LRESULT(1),
            // 非客户区绘制：不要画任何东西
            WM_NCPAINT => return LRESULT(0),
            // 命中测试：整窗都是客户区。WS_EX_TRANSPARENT（穿透）在更上层拦，
            // 不会走到这里。
            //
            // 曾经想在这里做"局部放行"（控件区域 HTCLIENT、其余 HTTRANSPARENT），
            // 但 HTTRANSPARENT 只对**同一线程**的窗口生效，跨进程的点击不会往下传 ——
            // 结果是控件能点、词板整块却挡住了下面的游戏。现在改成悬停线程按
            // 光标位置逐拍切换整窗穿透（见 hover.rs 的 cursor_in_media）。
            WM_NCHITTEST => return LRESULT(1), // HTCLIENT
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }

    /// 安装子类化。同一个窗口重复调用只替换一次（SetWindowSubclass 本身对
    /// 同一 (hwnd, proc, id) 幂等）。
    pub fn subclass_frameless(hwnd: HWND, keep_open: bool) -> bool {
        use windows::Win32::UI::Shell::SetWindowSubclass;
        let data = usize::from(keep_open);
        unsafe { SetWindowSubclass(hwnd, Some(frameless_proc), SUBCLASS_ID, data).as_bool() }
    }

    #[allow(dead_code)]
pub fn dwm_frameless(hwnd: HWND) {
        use windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
        use windows::Win32::UI::Controls::MARGINS;
        let m = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        }
    }
}
