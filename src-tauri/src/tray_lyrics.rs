//! 任务栏歌词：一个紧随任务栏几何的独立透明窗口。
//!
//! 不嵌进任务栏（Win11 的 deskband 已经废弃，子窗口方案扛不住 explorer 重绘），
//! 而是自己算位置、自己摆：
//! - 任务栏在哪边、多高、是否自动隐藏 —— 用窗口矩形，很便宜，可以常查
//! - 任务栏上哪些位置被图标占着 —— 用 UI Automation 读按钮矩形，贵，只在"换一句歌词"时算一次
//!
//! 自动避让是一个**独立开关**：开着才去识别空档，关掉就按「左 / 中 / 右」固定段落摆，
//! 两者互不影响。避让失败有三级降级：沿用上一次的结果 → 退到固定安全区 → 这一句不显示。
//!
//! 全屏程序（游戏 / 全屏视频 / 无边框全屏）在前台时整个窗口隐藏 —— 判定看
//! 前台窗口是否盖住了所在显示器的整块画面，不依赖用户有没有在游戏模式里标记它。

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
    /// 自动避让：开 = 找图标空档；关 = 按 position 固定段落
    pub auto_avoid: bool,
    /// left / center / right（auto_avoid 关掉时生效）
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
            auto_avoid: true,
            position: "center".into(),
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
/// 上一次真正落地的矩形，用来判断"位置有没有变"，避免每句都刷日志
static LAST_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);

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
    let Ok(hwnd) = (unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }) else {
        log_once("任务栏歌词：找不到任务栏窗口，这一句不更新位置");
        return Ok(None);
    };
    let mut tb = RECT::default();
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut tb) }.is_err() {
        log_once("任务栏歌词：读不到任务栏矩形");
        return Ok(None);
    }

    // 全屏程序在前台时不显示（游戏、全屏视频、无边框全屏）
    if crate::game::game_is_on() {
        return hide(&win, "hidden", "前台是标记过的游戏");
    }
    if foreground_covers_screen() {
        return hide(&win, "hidden", "前台窗口铺满整屏（全屏程序）");
    }

    let tb_w = tb.right - tb.left;
    let tb_h = tb.bottom - tb.top;
    if tb_w <= 0 || tb_h <= 0 {
        return Ok(None);
    }
    // 自动隐藏把任务栏收到屏幕外时，高度会变得很小
    let auto_hidden = tb_h < 8 || tb.top < -8;
    if auto_hidden {
        return hide(&win, "hidden", "任务栏自动隐藏");
    }

    // 设置里是逻辑像素，SetWindowPos 要物理像素 —— 按窗口所在屏的缩放比换算，
    // 否则 125% / 150% 缩放下"最大宽度"会明显偏小。
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let pad = (c.pad.max(0.0) * scale).round() as i32;
    let min_w = (c.min_width.max(60.0) * scale).round() as i32;
    let max_w = (c.max_width.clamp(120.0, 1600.0) * scale).round() as i32;
    let off_x = (c.offset_x * scale).round() as i32;
    let off_y = (c.offset_y * scale).round() as i32;

    // 只在"底部/顶部"的任务栏上做水平避让；竖排任务栏（Win10 老样式）退到固定段
    let horizontal = tb_w >= tb_h;
    let (zone_start, zone_end, fallback) = if !horizontal {
        // 竖向任务栏：整条宽度就是窗口宽度，用固定段
        (tb.left, tb.right, true)
    } else if c.auto_avoid {
        resolve_auto(tb, pad, min_w)
    } else {
        let (a, b) = fixed_zone(tb, pad, &c.position);
        (a, b, false)
    };

    let avail = zone_end - zone_start;
    if avail < min_w {
        crate::logbuf::info(&format!("任务栏歌词：可用宽度只有 {avail}px，这一句不显示"));
        return hide(&win, "hidden", "可用宽度不足");
    }

    // 宽度：可用宽度与设定上限取小；固定段落时也要留出左右留白
    let width = max_w.min(avail - pad * 2).max(min_w.min(avail));
    let x = (zone_start + (avail - width) / 2 + off_x).clamp(tb.left, (tb.right - width).max(tb.left));
    // 高度严格夹在任务栏里：上下各留 2px，字永远不会被屏幕边缘裁掉
    let height = (tb_h - 4).max(18);
    let y = (tb.top + (tb_h - height) / 2 + off_y).clamp(tb.top, (tb.bottom - height).max(tb.top));

    // 一次 SetWindowPos 完成移动 + 尺寸 + 置顶 + 显示。
    // 不能用 tao 的 set_position/set_size/show：它们会整份重写样式位，把置顶抹掉。
    #[cfg(windows)]
    crate::window::effects::place_topmost(&win, x, y, width, height);
    #[cfg(windows)]
    crate::window::effects::set_click_through(&win, true);
    RUNNING.store(true, Ordering::Relaxed);

    // 位置真的变了才记日志：换句时位置通常一样，别把日志刷满
    let changed = {
        let mut g = LAST_RECT.lock().unwrap_or_else(|e| e.into_inner());
        let diff = g.map(|(a, b, c2, d)| (a, b, c2, d) != (x, y, width, height)).unwrap_or(true);
        *g = Some((x, y, width, height));
        diff
    };
    if changed {
        crate::logbuf::info(&format!(
            "任务栏歌词：摆到 ({x},{y}) {width}x{height}px 模式={}{}",
            if c.auto_avoid {
                "自动避让"
            } else {
                c.position.as_str()
            },
            if fallback { "（降级）" } else { "" }
        ));
    }

    Ok(Some(TrayPlacement {
        x,
        y,
        width,
        height,
        mode: if c.auto_avoid {
            "auto".into()
        } else {
            c.position.clone()
        },
        fallback,
    }))
}

/// 隐藏窗口并记一次原因（同样的原因连续出现时只记一次，免得刷屏）。
#[cfg(windows)]
fn hide(
    win: &tauri::WebviewWindow,
    mode: &str,
    reason: &str,
) -> Result<Option<TrayPlacement>, String> {
    let _ = win.hide();
    log_once(&format!("任务栏歌词：隐藏（{reason}）"));
    Ok(Some(TrayPlacement {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
        mode: mode.into(),
        fallback: false,
    }))
}

/// 同一条原因的日志 10 秒内只写一次
#[cfg(windows)]
fn log_once(msg: &str) {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    static SEEN: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let map = SEEN.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some(t) = g.get(msg) {
        if now.duration_since(*t) < Duration::from_secs(10) {
            return;
        }
    }
    g.insert(msg.to_string(), now);
    drop(g);
    crate::logbuf::info(msg);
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

/// 前台窗口是否铺满了所在显示器（全屏游戏、全屏视频、无边框全屏）。
///
/// 只看"几何覆盖"，不看程序有没有被标记成游戏 —— 用户要的是"全屏时不显示"，
/// 而不只是"我标记过的那个游戏不显示"。浏览器窗口最大化时会避开任务栏，
/// 盖不满整屏，所以不会被误判。
#[cfg(windows)]
fn foreground_covers_screen() -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowRect,
    };

    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        // 桌面/任务栏本身不算全屏程序
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf);
        let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        if matches!(
            class.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
        ) {
            return false;
        }
        let mut wr = RECT::default();
        if GetWindowRect(fg, &mut wr).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        let m = mi.rcMonitor;
        let cover_w = (wr.right.min(m.right) - wr.left.max(m.left)).max(0);
        let cover_h = (wr.bottom.min(m.bottom) - wr.top.max(m.top)).max(0);
        let mon_w = (m.right - m.left).max(1);
        let mon_h = (m.bottom - m.top).max(1);
        // 宽高都覆盖到 96% 以上才认：最大化窗口底部会让出任务栏，达不到
        cover_w * 100 / mon_w >= 96 && cover_h * 100 / mon_h >= 96
    }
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
