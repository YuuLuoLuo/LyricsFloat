//! 任务栏歌词：一个紧随任务栏几何的独立透明窗口。
//!
//! 不嵌进任务栏（Win11 的 deskband 已经废弃，子窗口方案扛不住 explorer 重绘），
//! 而是自己算位置、自己摆：
//! - 任务栏在哪边、多高、是否自动隐藏 —— 用 `SHAppBarMessage` + 窗口矩形，很便宜，可以常查
//! - 任务栏上哪些位置被图标占着 —— 用 UI Automation 读按钮矩形，贵，只在"换一句歌词"时算一次
//!
//! 避让失败有三级降级：沿用上一次的结果 → 退到固定安全区（右侧给托盘留位置）→ 这一句不显示。
//! 全屏程序（游戏/全屏视频）在前台时整个窗口不显示。

use serde::{Deserialize, Serialize};
use tauri::Manager;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// 前端下发的任务栏歌词配置。样式相关的（字体颜色）留在前端，这里只管几何。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayCfg {
    pub enabled: bool,
    /// 最大宽度（逻辑像素）
    pub max_width: f64,
    /// 左右留白
    pub pad: f64,
    /// 空档小于这个宽度就不显示
    pub min_width: f64,
    /// auto = 自动避让；left / center / right = 固定段落
    pub position: String,
    /// 用户微调
    pub offset_x: f64,
    pub offset_y: f64,
}

impl Default for TrayCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            max_width: 480.0,
            pad: 12.0,
            min_width: 160.0,
            position: "auto".into(),
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }
}

/// 给前端回传的定位结果，方便在设置页显示"现在贴在哪"。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayPlacement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// auto / left / center / right / hidden
    pub mode: String,
    /// 是否退到了固定安全区（UIA 没拿到）
    pub fallback: bool,
}

static CFG: Mutex<Option<TrayCfg>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// 上一次 UIA 算出来的可用区间（物理像素 x 起止），UIA 失败时沿用
static LAST_GAP: Mutex<Option<(i32, i32)>> = Mutex::new(None);

fn cfg() -> TrayCfg {
    CFG.lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

pub fn is_running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

/// 前端的设置变化都会走到这里：开关、宽度、位置模式。
#[tauri::command]
pub async fn tray_apply(app: tauri::AppHandle, cfg: TrayCfg) -> Result<Option<TrayPlacement>, String> {
    let on = cfg.enabled;
    if let Ok(mut g) = CFG.lock() {
        *g = Some(cfg);
    }
    if !on {
        RUNNING.store(false, Ordering::Relaxed);
        if let Some(w) = app.get_webview_window("tray") {
            let _ = w.hide();
        }
        return Ok(None);
    }
    ensure_window(&app)?;
    let place = place(&app).await?;
    Ok(place)
}

/// 换一句歌词时调一次：重新识别任务栏上的空档并归位。
#[tauri::command]
pub async fn tray_reposition(app: tauri::AppHandle) -> Result<Option<TrayPlacement>, String> {
    if !is_running() {
        return Ok(None);
    }
    place(&app).await
}

/// 没有窗口就按需创建一个 —— 不开这个功能时连 WebView2 都不建，内存占用为零。
fn ensure_window(app: &tauri::AppHandle) -> Result<(), String> {
    if app.get_webview_window("tray").is_some() {
        return Ok(());
    }
    use tauri::{WebviewUrl, WebviewWindowBuilder};
    let win = WebviewWindowBuilder::new(app, "tray", WebviewUrl::App("index.html".into()))
        .title("LyricsFloat 任务栏歌词")
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .resizable(false)
        .visible(false)
        .inner_size(480.0, 40.0)
        .build()
        .map_err(|e| format!("创建任务栏歌词窗口失败：{e}"))?;

    // 不抢焦点、点击穿透：任务栏那块地方本该留给用户的图标
    #[cfg(windows)]
    crate::window::effects::set_click_through(&win, true);
    #[cfg(windows)]
    crate::window::effects::strip_caption(&win, false);
    let _ = win.set_always_on_top(true);
    Ok(())
}

/// 算位置、移动窗口、显示。整个流程都在阻塞线程里跑（UIA 可能几十毫秒）。
async fn place(app: &tauri::AppHandle) -> Result<Option<TrayPlacement>, String> {
    let handle = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || place_blocking(&handle))
        .await
        .map_err(|e| e.to_string())?;
    res
}

#[cfg(windows)]
fn place_blocking(app: &tauri::AppHandle) -> Result<Option<TrayPlacement>, String> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    use windows::core::w;

    let Some(win) = app.get_webview_window("tray") else {
        return Ok(None);
    };
    let c = cfg();

    // 任务栏矩形（物理像素）
    let hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }
        .map_err(|e| format!("找不到任务栏：{e}"))?;
    let mut tb = RECT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut tb) }
        .map_err(|e| format!("读不到任务栏位置：{e}"))?;

    // 全屏程序在前台时不显示（游戏、全屏视频）
    if crate::game::game_is_on() {
        let _ = win.hide();
        return Ok(None);
    }

    let tb_w = tb.right - tb.left;
    let tb_h = tb.bottom - tb.top;
    if tb_w <= 0 || tb_h <= 0 {
        return Ok(None);
    }
    // 自动隐藏把任务栏收到屏幕外时，高度会变得很小
    let auto_hidden = tb_h < 8 || tb.top < -8;
    if auto_hidden {
        let _ = win.hide();
        return Ok(Some(TrayPlacement {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            mode: "hidden".into(),
            fallback: false,
        }));
    }

    // 只在"底部/顶部"的任务栏上做水平避让；竖排任务栏（Win10 老样式）退到固定段
    let horizontal = tb_w >= tb_h;
    let pad = c.pad.max(0.0) as i32;
    let min_w = c.min_width.max(60.0) as i32;
    let max_w = c.max_width.clamp(120.0, 1200.0) as i32;

    // 可用区间（物理像素）
    let (gap_start, gap_end, fallback) = if !horizontal {
        // 竖向任务栏：整条宽度就是窗口宽度，用固定段
        (tb.left, tb.right, true)
    } else if c.position == "auto" {
        resolve_auto(tb, pad, min_w)
    } else {
        let (a, b) = fixed_zone(tb, pad, &c.position);
        (a, b, false)
    };

    let avail = gap_end - gap_start;
    if avail < min_w {
        let _ = win.hide();
        crate::logbuf::info(&format!("任务栏歌词：可用宽度只有 {avail}px，这一句不显示"));
        return Ok(Some(TrayPlacement {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            mode: "hidden".into(),
            fallback,
        }));
    }

    // 宽度：取可用宽度与设定上限的较小值；auto 模式下默认铺满可用空档
    let width = if c.position == "auto" {
        avail.min(max_w).max(min_w.min(avail))
    } else {
        max_w.min(avail - pad * 2)
    };
    let x = gap_start + (avail - width) / 2 + c.offset_x as i32;
    // 高度留一点上下呼吸：任务栏 48px 时给 36px，字才不至于贴边
    let height = (tb_h - 8).max(20);
    let y = tb.top + (tb_h - height) / 2 + c.offset_y as i32;

    let _ = win.set_position(tauri::PhysicalPosition::new(x, y));
    let _ = win.set_size(tauri::PhysicalSize::new(width.max(80), height));
    let _ = win.show();
    RUNNING.store(true, Ordering::Relaxed);

    Ok(Some(TrayPlacement {
        x,
        y,
        width,
        height,
        mode: c.position.clone(),
        fallback,
    }))
}

#[cfg(not(windows))]
fn place_blocking(_app: &tauri::AppHandle) -> Result<Option<TrayPlacement>, String> {
    Err("仅支持 Windows".into())
}

/// auto 模式：优先用这次 UIA 算出来的空档，其次上一次的，最后退固定安全区。
/// 返回 (起, 止, 是否降级)。
#[cfg(windows)]
fn resolve_auto(
    tb: windows::Win32::Foundation::RECT,
    pad: i32,
    min_w: i32,
) -> (i32, i32, bool) {
    if let Some((a, b)) = scan_gaps(tb, pad) {
        if b - a >= min_w {
            if let Ok(mut g) = LAST_GAP.lock() {
                *g = Some((a, b));
            }
            return (a, b, false);
        }
    }
    if let Some((a, b)) = last_gap() {
        return (a, b, true);
    }
    let (a, b) = safe_zone(tb, pad);
    (a, b, true)
}

fn last_gap() -> Option<(i32, i32)> {
    LAST_GAP.lock().ok().and_then(|g| *g)
}

/// 固定段：左 / 中 / 右，各占任务栏可用宽度的一部分
#[cfg(windows)]
fn fixed_zone(tb: windows::Win32::Foundation::RECT, pad: i32, pos: &str) -> (i32, i32) {
    let w = tb.right - tb.left - pad * 2;
    let seg = (w / 3).max(120);
    let start = tb.left + pad;
    match pos {
        "left" => (start, start + seg),
        "right" => (tb.right - pad - seg, tb.right - pad),
        _ => {
            let mid = start + (w - seg) / 2;
            (mid, mid + seg)
        }
    }
}

/// 兜底安全区：右侧给托盘留 200px，剩下靠中间的一段
#[cfg(windows)]
fn safe_zone(tb: windows::Win32::Foundation::RECT, pad: i32) -> (i32, i32) {
    let start = tb.left + pad;
    let end = (tb.right - pad - 200).max(start + 200);
    (start, end)
}

/// 用 UI Automation 读出任务栏上所有按钮的矩形，返回最大的连续空白。
#[cfg(windows)]
fn scan_gaps(tb: windows::Win32::Foundation::RECT, pad: i32) -> Option<(i32, i32)> {
    use windows::core::{VARIANT, w};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, TreeScope_Descendants,
    };
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let hwnd = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok()?;
        let root: IUIAutomationElement = uia.ElementFromHandle(hwnd).ok()?;
        let all = root.FindAll(TreeScope_Descendants, &uia.CreateTrueCondition().ok()?).ok()?;
        let n = all.Length().ok()?;

        // 收集所有"像按钮"的矩形
        let mut rects: Vec<(i32, i32)> = Vec::new();
        for i in 0..n {
            let Ok(el) = all.GetElement(i) else { continue };
            let Ok(r) = el.CurrentBoundingRectangle() else { continue };
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            // 过小的是装饰/分隔，过大的是容器本身
            if w < 8 || h < 8 {
                continue;
            }
            if w >= tb.right - tb.left - 4 {
                continue;
            }
            rects.push((r.left, r.right));
        }
        let _ = VARIANT::default();

        // 任务栏上被占用的区间（合并相交的）
        rects.sort_by_key(|(a, _)| *a);
        let mut used: Vec<(i32, i32)> = Vec::new();
        for (a, b) in rects {
            if let Some(last) = used.last_mut() {
                if a <= last.1 + 2 {
                    last.1 = last.1.max(b);
                    continue;
                }
            }
            used.push((a, b));
        }

        // 在 [left+pad, right-pad] 里扣掉占用段，找最大空白
        let start = tb.left + pad;
        let end = tb.right - pad;
        let mut best: Option<(i32, i32)> = None;
        let mut cursor = start;
        for (a, b) in used {
            if a > cursor {
                let w = a.min(end) - cursor;
                if w > 0 && best.map(|(x, y)| w > y - x).unwrap_or(true) {
                    best = Some((cursor, a.min(end)));
                }
            }
            cursor = cursor.max(b);
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            let w = end - cursor;
            if w > 0 && best.map(|(x, y)| w > y - x).unwrap_or(true) {
                best = Some((cursor, end));
            }
        }
        best
    }
}

#[cfg(not(windows))]
fn scan_gaps(_tb: (), _pad: i32) -> Option<(i32, i32)> {
    None
}
