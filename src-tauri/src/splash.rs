//! 更新过程中的等待小窗。
//!
//! 「立即重启」之后有一段真空：旧进程优雅退出、新进程初始化 Tauri 与 WebView2，
//! 实测 5～10 秒。这段时间桌面什么都没有，用户很容易以为更新失败。
//!
//! 这里在新进程**初始化 Tauri 之前**（同一个主线程）用纯 Win32 建一个小窗，
//! 把这段空档盖住；等设置页真正挂载好（前端调 `splash_done`）再关掉。
//! 不走独立 exe：换完文件后旧进程是「先 spawn 新进程再退出」，
//! 新进程起来只隔几十毫秒，用不着再单独解包一个程序。
//!
//! 窗口不抢焦点（`WS_EX_NOACTIVATE`）、不进任务栏和 Alt-Tab（`WS_EX_TOOLWINDOW`），
//! 所以即使用户正在全屏游戏里，也只是短暂出现一小块提示。

#![cfg(windows)]

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Once;
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, FillRect, SelectObject,
    SetBkMode, SetTextColor, SetWindowRgn, UpdateWindow, DEFAULT_CHARSET, DEFAULT_QUALITY,
    FF_DONTCARE, HDC, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetSystemMetrics,
    PeekMessageW, RegisterClassW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    MSG, PM_REMOVE, SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNOACTIVATE, WM_CLOSE, WM_DESTROY,
    WM_ERASEBKGND, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("LyricsFloatUpdateSplash");
const TITLE: PCWSTR = w!("正在更新 LyricsFloat");
const TEXT: &str = "正在更新 LyricsFloat …";

/// 窗口句柄。0 = 没建 / 已销毁。
static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static REGISTER: Once = Once::new();

fn hwnd() -> HWND {
    HWND(HWND_RAW.load(Ordering::SeqCst) as *mut core::ffi::c_void)
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(h);
            LRESULT(0)
        }
        // 自己画背景：默认的白色会在圆角外露出直角
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE => {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            HWND_RAW.store(0, Ordering::SeqCst);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

unsafe fn paint(h: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let dc: HDC = BeginPaint(h, &mut ps);
    if dc.is_invalid() {
        return;
    }
    let mut rc = RECT::default();
    let _ = GetClientRect(h, &mut rc);

    // 背景 #121317，跟设置页一个色
    let bg = CreateSolidBrush(COLORREF(0x00171312));
    FillRect(dc, &rc, bg);
    let _ = DeleteObject(bg);

    let scale = (GetDpiForSystem() as i32 * 100 / 96).clamp(100, 400);
    let font = CreateFontW(
        -13 * scale / 100,
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        0,
        0,
        DEFAULT_QUALITY.0 as u32,
        FF_DONTCARE.0 as u32,
        w!("Microsoft YaHei UI"),
    );
    let old = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0x00EAE7E6));

    let mut buf: Vec<u16> = TEXT.encode_utf16().collect();
    let mut trc = rc;
    windows::Win32::Graphics::Gdi::DrawTextW(
        dc,
        &mut buf,
        &mut trc,
        windows::Win32::Graphics::Gdi::DT_CENTER
            | windows::Win32::Graphics::Gdi::DT_VCENTER
            | windows::Win32::Graphics::Gdi::DT_SINGLELINE,
    );

    SelectObject(dc, old);
    let _ = DeleteObject(font);
    let _ = EndPaint(h, &ps);
}

/// 建窗并显示。**必须在主线程调用**（窗口消息要由主线程的消息循环分发）。
pub fn show() {
    if HWND_RAW.load(Ordering::SeqCst) != 0 {
        return;
    }
    unsafe {
        // 进程此时还是 DPI 无感知的（Tauri 还没初始化），
        // 不先声明的话系统会把窗口按虚拟坐标拉伸，字会糊成一团。
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let Ok(inst) = GetModuleHandleW(None) else {
            return;
        };
        REGISTER.call_once(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: windows::Win32::Foundation::HINSTANCE(inst.0),
                hIcon: Default::default(),
                hCursor: Default::default(),
                // 类背景刷给深色：圆角边上那圈没人画到的像素，
                // 不设的话会露出系统默认的白色，看起来就是"四周有白点"
                hbrBackground: CreateSolidBrush(COLORREF(0x00171312)),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: CLASS_NAME,
            };
            RegisterClassW(&wc);
        });

        let scale = (GetDpiForSystem() as i32 * 100 / 96).clamp(100, 400);
        let (w, h) = (268 * scale / 100, 96 * scale / 100);
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let x = (sw - w) / 2;
        // 略高于正中：视觉重心更稳，也不会挡住底部的任务栏
        let y = (sh - h) / 2 - sh / 10;

        let created = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS_NAME,
            TITLE,
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            windows::Win32::Foundation::HINSTANCE(inst.0),
            None,
        );
        let Ok(hwnd) = created else {
            return;
        };
        // 圆角：椭圆区域做圆角矩形，半径随 DPI 走
        let r = 14 * scale / 100;
        let rgn = windows::Win32::Graphics::Gdi::CreateRoundRectRgn(0, 0, w, h, r, r);
        SetWindowRgn(hwnd, rgn, true);

        // Win11 会给窗口描一圈 1px 边框（浅色）+ 系统圆角，DWM 画的这部分不受
        // SetWindowRgn 约束，于是圆角外沿会透出一圈白点。三件事一起关掉。
        use windows::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
            DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        };
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const core::ffi::c_void,
            4,
        );
        let no_border: u32 = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &no_border as *const u32 as *const core::ffi::c_void,
            4,
        );
        // 圆角由我们自己裁，别让系统再套一层
        let no_round: i32 = 1; // DWMWCP_DONOTROUND
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &no_round as *const i32 as *const core::ffi::c_void,
            4,
        );

        HWND_RAW.store(hwnd.0 as isize, Ordering::SeqCst);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(hwnd);
    }
}

/// 抽空处理本线程的窗口消息。
///
/// Tauri 的事件循环还没起来时没人分发消息，窗口会变成「未响应」的白块，
/// 所以等旧进程退出的那段循环里要自己 pump 一下。
pub fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// 立刻销毁。只能在主线程、Tauri 事件循环起来之前用。
pub fn close_now() {
    let h = hwnd();
    if h.0.is_null() {
        return;
    }
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(h);
    }
    HWND_RAW.store(0, Ordering::SeqCst);
    pump();
}

/// 延迟关闭：只投递消息、不直接操作窗口，跨线程安全。
pub fn close_soon(after: Duration) {
    if HWND_RAW.load(Ordering::SeqCst) == 0 {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(after);
        let raw = HWND_RAW.load(Ordering::SeqCst);
        if raw == 0 {
            return;
        }
        unsafe {
            let h = HWND(raw as *mut core::ffi::c_void);
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                h,
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });
}
