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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::tray_native;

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
    /// 「显示范围预览」开着：给词条画底色边框，这时候不要因为"没在播放"就藏起来
    pub debug: bool,
    /// 没有在播放（读不到会话）时关掉任务栏歌词
    pub hide_idle: bool,
    /// 暂停后隐藏
    pub pause_hide: bool,
    /// 暂停后多久隐藏（毫秒）
    pub pause_delay_ms: f64,
    // ---- 样式（自绘窗口要自己排字，全部下发给渲染层）----
    pub font_family: String,
    pub font_size: f64,
    pub font_weight: i32,
    /// #rrggbb
    pub color: String,
    /// left / center / right
    pub align: String,
    /// scroll / ellipsis / shrink
    pub scroll: String,
    /// fade / slide / none
    pub anim: String,
    /// 滑动方向：up / down / left / right（anim = slide 时才有意义）
    #[serde(default = "default_anim_dir")]
    pub anim_dir: String,
    /// single / double：双行 = 当前句 + 下一句（或翻译）
    ///
    /// 第二行**文字**由前端算好再传（`tray_line` 的 `second`），这里只留行数；
    /// "优先翻译"是前端选内容时的事，后端不需要知道。
    #[serde(default = "default_lines")]
    pub lines: String,
    /// 显示封面
    #[serde(default)]
    pub cover: bool,
    /// 封面在 left / right
    #[serde(default = "default_cover_side")]
    pub cover_side: String,
    /// 歌名 / 歌手摆哪：auto = 跟着歌词对齐，left / right = 固定
    #[serde(default = "default_info_pos")]
    pub info_pos: String,
    /// 鼠标停留 0.3 秒后显示媒体控件
    #[serde(default)]
    pub media: bool,
    /// 是否画整条的圆角底色
    #[serde(default = "default_backdrop")]
    pub backdrop: bool,
    /// 底色 #rrggbb
    #[serde(default = "default_backdrop_color")]
    pub backdrop_color: String,
    /// 底色只在鼠标悬停到这一条上时显示
    #[serde(default)]
    pub backdrop_hover: bool,
    /// 底色不透明度 0..1
    #[serde(default = "default_backdrop_opacity")]
    pub backdrop_opacity: f64,
    // ---- 歌词展示开关（歌词引擎按这些算任务栏文案）----
    #[serde(default = "default_true")]
    pub show_lyric: bool,
    #[serde(default)]
    pub show_title: bool,
    #[serde(default)]
    pub show_artist: bool,
    #[serde(default = "default_no_lyric")]
    pub no_lyric: String,
    #[serde(default)]
    pub trans_second: bool,
    #[serde(default = "default_color_mode")]
    pub color_mode: String,
}

fn default_anim_dir() -> String {
    "up".into()
}

fn default_lines() -> String {
    "single".into()
}

fn default_cover_side() -> String {
    "left".into()
}

fn default_info_pos() -> String {
    "auto".into()
}

fn default_backdrop() -> bool {
    false
}

fn default_backdrop_color() -> String {
    "#16161a".into()
}

fn default_backdrop_opacity() -> f64 {
    0.88
}
fn default_true() -> bool {
    true
}
fn default_no_lyric() -> String {
    "hide".into()
}
fn default_color_mode() -> String {
    "fixed".into()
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
            debug: false,
            hide_idle: true,
            pause_hide: false,
            pause_delay_ms: 3000.0,
            font_family: "Microsoft YaHei UI".into(),
            font_size: 13.0,
            font_weight: 500,
            color: "#ffffff".into(),
            align: "left".into(),
            scroll: "scroll".into(),
            anim: "fade".into(),
            anim_dir: default_anim_dir(),
            lines: default_lines(),
            cover: false,
            cover_side: default_cover_side(),
            info_pos: default_info_pos(),
            media: false,
            backdrop: default_backdrop(),
            backdrop_color: default_backdrop_color(),
            backdrop_hover: false,
            backdrop_opacity: default_backdrop_opacity(),
            show_lyric: true,
            show_title: false,
            show_artist: false,
            no_lyric: "hide".into(),
            trans_second: false,
            color_mode: "fixed".into(),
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
/// 置顶守护线程是否已经在跑（只起一次）
static KEEPER: AtomicBool = AtomicBool::new(false);
/// 是不是因为"全屏程序/游戏"被门控藏起来的
///
/// 以前这类隐藏只在换句时判断一次，于是：全屏游戏刚起来的那几秒还挂着；
/// 藏起来以后又再也不会自己回来（`tray_reposition` 见到 `!is_running()` 直接返回）。
/// 记住这个来源，等全屏程序退出时由守护线程重新摆回来。
static GATED: AtomicBool = AtomicBool::new(false);
/// 是不是因为"没在播放 / 已暂停 / 游戏要求关掉"被藏起来的
///
/// 和 GATED 分开记：这几类隐藏都要能在条件消失后自己回来，
/// 所以守护线程得知道"上次是我自己藏的还是本来就该藏"。
static HELD: AtomicBool = AtomicBool::new(false);
/// 暂停开始的时刻（算隐藏延迟用）
static PAUSE_SINCE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
/// 上一次 UIA 算出来的可用区间（物理像素 x 起止），UIA 失败时沿用
static LAST_GAP: Mutex<Option<(i32, i32)>> = Mutex::new(None);
/// 上一次真正落地的矩形，用来判断"位置有没有变"，避免每句都刷日志
static LAST_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);
/// 上一次算位置时看到的任务栏矩形（物理像素 left/top/right/bottom）。
/// 任务栏被挪位置 / 改缩放 / 换边以后，这个值就变了 —— 守护线程据此立刻重摆。
static LAST_TB: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);
/// 样式下发代数：每次 tray_apply / 切开关 +1，歌词引擎据此重推一次当前句颜色/封面
static STYLE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 任务栏矩形的当前值（读不到返回 None）
#[cfg(windows)]
fn taskbar_rect() -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};
    use windows::core::w;

    unsafe {
        let hwnd = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        Some((r.left, r.top, r.right, r.bottom))
    }
}

/// 任务栏相对上一次摆放有没有变过（读不到就当没变，别乱动）
#[cfg(windows)]
fn taskbar_moved() -> bool {
    let Some(now) = taskbar_rect() else { return false };
    let g = LAST_TB.lock().unwrap_or_else(|e| e.into_inner());
    g.map(|o| o != now).unwrap_or(false)
}

/// 任务栏按钮的 UI Automation 控件类型 ID（UIA_ButtonControlTypeId / SplitButton）
const UIA_BUTTON: i32 = 50000;
const UIA_SPLITBUTTON: i32 = 50031;

fn is_button_type(ct: windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID) -> bool {
    ct.0 == UIA_BUTTON || ct.0 == UIA_SPLITBUTTON
}

fn cfg() -> TrayCfg {
    CFG.lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

pub fn is_running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

/// 歌词引擎读取任务栏展示/几何配置
pub(crate) fn engine_tray_cfg() -> TrayCfg {
    cfg()
}

pub(crate) fn engine_style_gen() -> u64 {
    STYLE_GEN.load(Ordering::Relaxed)
}

/// 歌词引擎直连更新任务栏这一句（替代旧前端 tray_line）
pub(crate) fn engine_set_line(
    app: &tauri::AppHandle,
    text: String,
    key: u64,
    color: String,
    second: String,
    title: String,
    artist: String,
    playing: bool,
) {
    if !color.trim().is_empty() && tray_native::alive() {
        tray_native::set_color(parse_hex_color(&color));
    }
    let changed = tray_native::set_line(text, second, title, artist, playing, key);
    if changed && is_running() && tray_native::alive() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = place(&app).await;
        });
    }
}

/// 歌词引擎直连更新/清除任务栏封面
pub(crate) fn engine_set_cover(width: u32, height: u32, px: Vec<u8>) {
    if width == 0 || height == 0 {
        tray_native::clear_cover();
        return;
    }
    tray_native::set_cover(width, height, px);
}

/// 有曲目起播时，若任务栏开关开着但窗口还没建，立即补建
pub(crate) fn engine_wake(app: &tauri::AppHandle) {
    let c = cfg();
    if !c.enabled || tray_native::alive() {
        return;
    }
    if crate::player::now_playing().is_none() || screen_blocked() || hold_reason().is_some() {
        return;
    }
    if ensure_window(app).is_ok() {
        let _ = place_blocking(app);
    }
}

/// 直接落地任务栏总开关（托盘菜单用，不依赖前端）。返回新的开关状态。
pub(crate) fn apply_enabled_direct(app: &tauri::AppHandle, on: bool) -> bool {
    let mut c = cfg();
    c.enabled = on;
    STYLE_GEN.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut g) = CFG.lock() {
        *g = Some(c.clone());
    }
    if !on {
        RUNNING.store(false, Ordering::Relaxed);
        HELD.store(false, Ordering::Relaxed);
        GATED.store(false, Ordering::Relaxed);
        tray_native::shutdown();
        return false;
    }
    tray_native::set_style(style_of(&c, 1.0));
    if crate::player::now_playing().is_some() {
        if ensure_window(app).is_ok() {
            let _ = place_blocking(app);
        }
    } else {
        start_keeper(app.clone());
    }
    true
}

/// 播放状态门控：没在播放 / 暂停超过延迟 → 藏起来。
///
/// 放在 Rust 而不是前端，是因为窗口藏起来以后 WebView2 里的定时器会被降频，
/// "暂停 5 秒后自己消失"这种事前端做不可靠。
fn playback_gate() -> Option<&'static str> {
    let c = cfg();
    // 预览模式下窗口是给用户看宽度的，别因为没在播放就藏
    if c.debug {
        return None;
    }
    match crate::player::now_playing() {
        None => {
            if let Ok(mut g) = PAUSE_SINCE.lock() {
                *g = None;
            }
            if c.hide_idle {
                Some("没有在播放")
            } else {
                None
            }
        }
        Some(np) if !np.playing => {
            if !c.pause_hide {
                return None;
            }
            let mut g = PAUSE_SINCE.lock().unwrap_or_else(|e| e.into_inner());
            match *g {
                // 刚暂停：先记时刻，到点再说
                None => {
                    *g = Some(std::time::Instant::now());
                    None
                }
                Some(t) if t.elapsed().as_millis() as f64 >= c.pause_delay_ms.max(0.0) => {
                    Some("已暂停")
                }
                Some(_) => None,
            }
        }
        Some(_) => {
            if let Ok(mut g) = PAUSE_SINCE.lock() {
                *g = None;
            }
            None
        }
    }
}

/// 现在是不是该把窗口收起来（游戏要求关 + 播放状态），返回原因
fn hold_reason() -> Option<&'static str> {
    if crate::game::game_hides_tray() {
        return Some("前台是要求关闭任务栏歌词的程序");
    }
    playback_gate()
}

/// 前端的设置变化都会走到这里：开关、宽度、位置模式、样式。
#[tauri::command]
pub async fn tray_apply(app: tauri::AppHandle, cfg: TrayCfg) -> Result<Option<TrayPlacement>, String> {
    let on = cfg.enabled;
    // 开着「无播放时关闭」又没有在播：连窗口都不建，省那几 MB
    let idle_skip = !cfg.debug && cfg.hide_idle && crate::player::now_playing().is_none();
    let style = style_of(&cfg, 1.0);
    crate::window::TRAY_ON.store(on, Ordering::Relaxed);
    STYLE_GEN.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut g) = CFG.lock() {
        *g = Some(cfg);
    }
    // 样式**先落地**再判显示：窗口不存在也要把样式存进 Frame（后续按需重建时沿用）
    tray_native::set_style(style.clone());
    if !on || idle_skip {
        RUNNING.store(false, Ordering::Relaxed);
        if idle_skip && on {
            HELD.store(true, Ordering::Relaxed);
        }
        tray_native::set_visible(false);
        if !on {
            // 关掉就是不要这个功能：把原生窗口连同渲染器一起拆掉（下次开启再建），
            // 不然只是隐藏，内存一个字节都不会降
            HELD.store(false, Ordering::Relaxed);
            GATED.store(false, Ordering::Relaxed);
            tray_native::shutdown();
            return Ok(None);
        }
        // 开着但当前没在播：先不建窗口（省内存），但守护线程要跑起来，
        // 等有曲目时（任务栏歌词现在不依赖词板页面了）自己把窗口建出来
        start_keeper(app.clone());
        return Ok(Some(TrayPlacement {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            mode: "hidden".into(),
            fallback: false,
        }));
    }
    ensure_window(&app)?;
    tray_native::set_style(style);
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

/// 只切总开关（不重发整份配置）。
///
/// 设置页开关直接调这个：词板窗口被全屏程序盖住时 WebView2 会把它的定时器挂起，
/// 靠 900ms 一次的跨窗口同步可能要等很久、甚至一直不生效 —— 而用户就在设置页里，
/// 它的 JS 一定是活的，改完立刻落地才靠谱。
#[tauri::command]
pub async fn tray_set_enabled(app: tauri::AppHandle, on: bool) -> Result<Option<TrayPlacement>, String> {
    let mut c = cfg();
    c.enabled = on;
    crate::window::TRAY_ON.store(on, Ordering::Relaxed);
    STYLE_GEN.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut g) = CFG.lock() {
        *g = Some(c.clone());
    }
    if !on {
        RUNNING.store(false, Ordering::Relaxed);
        HELD.store(false, Ordering::Relaxed);
        GATED.store(false, Ordering::Relaxed);
        tray_native::shutdown();
        return Ok(None);
    }
    ensure_window(&app)?;
    tray_native::set_style(style_of(&c, 1.0));
    place(&app).await
}

/// 没有窗口就按需创建一个 —— 不开这个功能时连窗口都不建，内存占用为零。
///
/// 窗口是原生分层窗口（嵌入任务栏的子窗口，`SetParent` 失败时降级 owner 顶层，见 `tray_native`），
/// 不是 WebView2：z-order 跟着任务栏走，不轮询抢置顶，也省掉一整个渲染进程。
fn ensure_window(_app: &tauri::AppHandle) -> Result<(), String> {
    tray_native::ensure()?;
    start_keeper(_app.clone());
    Ok(())
}

/// 把设置里的样式部分翻成绘制层要的东西
fn style_of(c: &TrayCfg, scale: f32) -> tray_native::Style {
    tray_native::Style {
        font_family: c.font_family.clone(),
        font_size: c.font_size,
        font_weight: c.font_weight,
        color: parse_hex_color(&c.color),
        align: match c.align.as_str() {
            "center" => 1,
            "right" => 2,
            _ => 0,
        },
        scroll: match c.scroll.as_str() {
            "ellipsis" => 1,
            "shrink" => 2,
            _ => 0,
        },
        anim: match c.anim.as_str() {
            "slide" => 1,
            "none" => 2,
            _ => 0,
        },
        anim_dir: match c.anim_dir.as_str() {
            "down" => 1,
            "left" => 2,
            "right" => 3,
            _ => 0,
        },
        debug: c.debug,
        lines: if c.lines == "double" { 2 } else { 1 },
        cover: c.cover,
        cover_side: if c.cover_side == "right" { 1 } else { 0 },
        info_pos: match c.info_pos.as_str() {
            "left" => 1,
            "right" => 2,
            _ => 0,
        },
        media: c.media,
        backdrop: c.backdrop,
        backdrop_color: parse_hex_color(&c.backdrop_color),
        backdrop_hover: c.backdrop_hover,
        backdrop_opacity: c.backdrop_opacity.clamp(0.0, 1.0) as f32,
        scale,
    }
}

/// `#rrggbb` / `#aarrggbb` → 0xAARRGGBB，认不出来就当白色
fn parse_hex_color(s: &str) -> u32 {
    let t = s.trim().trim_start_matches('#');
    match t.len() {
        6 => u32::from_str_radix(t, 16).map(|v| 0xFF00_0000 | v).unwrap_or(0xFFFF_FFFF),
        8 => u32::from_str_radix(t, 16).unwrap_or(0xFFFF_FFFF),
        _ => 0xFFFF_FFFF,
    }
}

/// 置顶守护。
///
/// 任务栏自己就是 TOPMOST：用户点它一下，资源管理器会把它抬到最顶层带里、排到我们
/// 前面，歌词立刻沉下去（透过亚克力只能看到一层模糊的字）。被压到后面的窗口还会
/// 被 WebView2 判定为"被遮挡"，页面里的定时器跟着停 —— 连歌词都不再走。
///
/// 状态守护。
///
/// 窗口的 owner 设成任务栏 + 前景事件补置顶以后，「点任务栏会沉下去」不用轮询解决 ——
/// owned 窗口随任务栏一起激活，EVENT_SYSTEM_FOREGROUND 只在前景是任务栏时抬一次。
/// 全屏门控仍是产品决定，系统不会替我们做。这里只留两件事：
/// - 全屏 / 播放状态门控；
/// - 条件消失以后把窗口自己摆回来。
fn start_keeper(app: tauri::AppHandle) {
    if KEEPER.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let mut tick: u32 = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(600));
            tick = tick.wrapping_add(1);
            if !tray_native::alive() {
                // 窗口没了：explorer 重启会把任务栏连同 owned 窗口一起销毁；
                // 或者开着歌词但起播前按需不建窗口。该显示时重建/创建。
                let want_build = is_running()
                    || (cfg().enabled
                        && crate::player::now_playing().is_some()
                        && !screen_blocked()
                        && hold_reason().is_none());
                if want_build && ensure_window(&app).is_ok() {
                    let _ = place_blocking(&app);
                }
                continue;
            }
            // 窗口还活着但 owner 已经不是当前那根任务栏：改任务栏对齐方式 / 图标缩放
            // 都会重启 explorer，旧窗口会"留着但 owner 指向旧任务栏"，
            // 表现出来就是任务栏歌词凭空消失。重新设 owner 就地救回来。
            if !tray_native::attached() {
                tray_native::reattach();
                if is_running() {
                    let _ = place_blocking(&app);
                }
                continue;
            }
            // 嵌入模式：任务栏的 XAML 内容桥随时可能被 explorer 抬到兄弟窗口顶端，
            // 把歌词盖住；每拍让窗口线程检查一次，被压下去就重新 HWND_TOP（已在顶上时是空操作）
            tray_native::keep_on_top();

            // 全屏程序在前台：藏起来。退出后自己回来。
            if screen_blocked() {
                if is_running() {
                    tray_native::set_visible(false);
                    RUNNING.store(false, Ordering::Relaxed);
                    GATED.store(true, Ordering::Relaxed);
                    log_once("任务栏歌词：隐藏（全屏程序在前台）");
                }
                continue;
            }
            if GATED.swap(false, Ordering::Relaxed) {
                let _ = place_blocking(&app);
                continue;
            }

            // 播放状态 / 游戏要求关掉
            if let Some(reason) = hold_reason() {
                if is_running() {
                    tray_native::set_visible(false);
                    RUNNING.store(false, Ordering::Relaxed);
                    log_once(&format!("任务栏歌词：隐藏（{reason}）"));
                }
                HELD.store(true, Ordering::Relaxed);
                continue;
            }
            if HELD.swap(false, Ordering::Relaxed) {
                let _ = place_blocking(&app);
                continue;
            }

            // 任务栏自己会变：换屏 / 改缩放 / 任务栏换边，`Shell_TrayWnd` 的矩形就变了；
            // 图标增减、通知区弹出则只有 UIA 才知道。前者 3 秒内跟一次，后者最多滞后
            // 30 秒（换句时还会立刻重算，那是更常见的时机）。
            if is_running() && (tick % 50 == 0 || (tick % 5 == 0 && taskbar_moved())) {
                let _ = place_blocking(&app);
            }
        }
    });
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
fn place_blocking(_app: &tauri::AppHandle) -> Result<Option<TrayPlacement>, String> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    use windows::core::w;

    if !tray_native::alive() {
        return Ok(None);
    }
    let c = cfg();

    // 播放状态门控先判：没在播 / 暂停超时就别去跑 UIA 算位置了
    if let Some(reason) = playback_gate() {
        return hide("hidden", reason);
    }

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

    // 用户在游戏模式里勾了「关闭任务栏歌词」时让开。
    // 注意这里**不再**是"只要是标记过的游戏就关" —— 那一条改成设置了，
    // 默认不关（无边框游戏里歌词还留着，全屏游戏由下面几条兜住）。
    if crate::game::game_hides_tray() {
        return hide("hidden", "前台是要求关闭任务栏歌词的程序");
    }
    if taskbar_covered() {
        return hide("hidden", "任务栏被全屏窗口盖住");
    }
    if foreground_covers_screen() {
        return hide("hidden", "前台窗口铺满整屏（全屏程序）");
    }

    let tb_w = tb.right - tb.left;
    let tb_h = tb.bottom - tb.top;
    if tb_w <= 0 || tb_h <= 0 {
        return Ok(None);
    }
    // 记下这次看到的任务栏矩形：守护线程拿它比对"任务栏是不是自己动了"
    if let Ok(mut g) = LAST_TB.lock() {
        *g = Some((tb.left, tb.top, tb.right, tb.bottom));
    }
    // 自动隐藏把任务栏收到屏幕外时，高度会变得很小
    let auto_hidden = tb_h < 8 || tb.top < -8;
    if auto_hidden {
        return hide("hidden", "任务栏自动隐藏");
    }

    // 设置里是逻辑像素，绘图层要物理像素 —— 按任务栏所在屏的缩放比换算，
    // 否则 125% / 150% 缩放下"最大宽度"会明显偏小。
    let scale = unsafe {
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
        (if dpi == 0 { 96 } else { dpi }) as f64 / 96.0
    }
    .max(0.5);
    let pad = (c.pad.max(0.0) * scale).round() as i32;
    let min_w = (c.min_width.max(60.0) * scale).round() as i32;
    let max_w = (c.max_width.clamp(120.0, 1600.0) * scale).round() as i32;
    let off_x = (c.offset_x * scale).round() as i32;
    let off_y = (c.offset_y * scale).round() as i32;

    // 只在"底部/顶部"的任务栏上做水平分区；竖排任务栏（Win10 老样式）整条就是一段
    let horizontal = tb_w >= tb_h;
    // 左 / 中 / 右 = 想去哪一带；自动避让 = 在那一带里绕开图标。
    let (zone_start, zone_end) = if horizontal {
        fixed_zone(tb, pad, &c.position)
    } else {
        (tb.left + pad, tb.right - pad)
    };
    let (gap_start, gap_end, fallback) = if c.auto_avoid && horizontal {
        // 空档从**整条任务栏**里找，再挑靠近目标区域的那一块。
        // 只在区域里找的话，区域边界会把连着的空白切断：右侧时窗口右边被时钟挡、
        // 左边被区域边界挡住，宽度永远长不上去（表现就是"加最大宽度把右边砍掉了"）。
        match pick_gap(tb, pad, &c.position, min_w) {
            GapPick::Fresh(a, b) => (a, b, false),
            GapPick::Zone => (zone_start, zone_end, true),
            // 这一拍读不到任务栏上的东西（刚重建 / 正在重排）：位置原地不动
            GapPick::Keep => return Ok(None),
        }
    } else {
        (zone_start, zone_end, false)
    };

    let zone_len = zone_end - zone_start;
    let gap_len = gap_end - gap_start;
    // 用哪一段：命中空档且够宽就用空档，否则退到整块区域
    let use_gap = c.auto_avoid && !fallback && gap_len >= min_w;
    let mut anchor_start = if use_gap { gap_start } else { zone_start };
    let mut anchor_len = if use_gap { gap_len } else { zone_len };

    // 空间不够宽时**不要藏窗口**。
    //
    // 以前这里两句都是直接 hide：调设置（拖宽度、切位置、切避让）的那几拍
    // 很容易算出"空档比最小宽度还窄"，窗口就当场消失、下一拍又出来 ——
    // 用户看到的就是"调设置时任务栏歌词偶现消失"。宁可退到整块区域、
    // 贴着任务栏边缘放一个窄一点的，也别让它闪。
    if anchor_len < min_w {
        anchor_start = tb.left + pad;
        anchor_len = (tb.right - tb.left - pad * 2).max(0);
    }
    if anchor_len < 60 {
        crate::logbuf::info(&format!("任务栏歌词：任务栏只有 {anchor_len}px 宽，这一句不显示"));
        return hide("hidden", "任务栏太窄");
    }
    // 宽度 = min(最大宽度, 这一段真正给得出的宽度)。命中空档时绝不超过空档，
    // 超过了就压图标；空档太窄时上面已经退到整块区域了。
    let width = max_w.min(anchor_len).max(min_w.min(anchor_len));
    // 朝哪边长大：左 = 贴左边界往右长；右 = 贴右边界往左长（加宽度时向左扩展，
    // 不会因为右边是图标/时钟就被砍掉）；中 = 两边对称。
    let base_x = match c.position.as_str() {
        "left" => anchor_start,
        "right" => anchor_start + anchor_len - width,
        _ => anchor_start + (anchor_len - width) / 2,
    };
    // 夹在任务栏里（不是夹在区域里：右侧加宽时本来就要往区域外扩）
    let x = (base_x + off_x).clamp(tb.left + pad, (tb.right - pad - width).max(tb.left + pad));
    // 高度严格夹在任务栏里：上下各留 2px，字永远不会被屏幕边缘裁掉
    let height = (tb_h - 4).max(18);
    let y = (tb.top + (tb_h - height) / 2 + off_y).clamp(tb.top, (tb.bottom - height).max(tb.top));

    // 尺寸/位置对齐到整逻辑像素：150% 缩放下 355px 物理 = 236.67 逻辑像素，
    // 自绘时那条 1px 边框就会一边 1px 一边 2px（"边框粗细不同"）。
    let snap = |v: f64| -> i32 { ((v / scale).round() * scale).round() as i32 };
    let (x, y, width, height) = (
        snap(x as f64),
        snap(y as f64),
        snap(width as f64),
        snap(height as f64),
    );

    // 顶层窗口直接用屏幕坐标。尺寸和位置一起交给绘图层，由 `UpdateLayeredWindow`
    // 一次提交（同时完成移动、缩放和内容更新，不会出现"先挪位置再画"的中间帧）。
    tray_native::set_scale(scale as f32);
    tray_native::place(x, y, width, height, true);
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
            "任务栏歌词：摆到 ({x},{y}) {width}x{height}px 上限={max_w} 区域={zone_len} 空档={gap_len} 可用={anchor_len} 模式={}{}",
            if c.auto_avoid {
                format!("自动避让/{}", c.position)
            } else {
                c.position.clone()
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
fn hide(mode: &str, reason: &str) -> Result<Option<TrayPlacement>, String> {
    tray_native::set_visible(false);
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

/// 自动避让这一拍算出什么。
///
/// 三态分清楚是有必要的：以前"UIA 什么都没读到"和"读到了但没有够宽的空档"
/// 都退到同一个地方，结果任务栏刚更新（explorer 重建、图标还在长）的那几拍
/// 会把窗口摆到图标上 —— 用户看到的就是"避让不生效"。
#[cfg(windows)]
enum GapPick {
    /// 找到一块现在就能用的空档
    Fresh(i32, i32),
    /// 读到了图标，但没有一块够宽的空档 —— 退到固定区域（老行为）
    Zone,
    /// 这一拍读不到有效信息 —— 保持原位，什么都别改
    Keep,
}

#[cfg(windows)]
fn pick_gap(
    tb: windows::Win32::Foundation::RECT,
    pad: i32,
    position: &str,
    min_w: i32,
) -> GapPick {
    let left = tb.left + pad;
    let right = tb.right - pad;
    let mid = (left + right) / 2;

    let mut all = space_gaps(tb, pad);
    if all.is_empty() {
        // 任务栏刚更新完的那几拍，UIA 常常一个元素都读不到；停一下再试一次。
        // 仍然读不到就认定"这一拍没有信息"，宁可不动，也不要按老坐标硬塞。
        std::thread::sleep(std::time::Duration::from_millis(40));
        all = space_gaps(tb, pad);
    }
    if all.is_empty() {
        return GapPick::Keep;
    }

    let gaps: Vec<(i32, i32)> = all.into_iter().filter(|(a, b)| b - a >= min_w).collect();
    let picked = match position {
        "left" => gaps.iter().min_by_key(|(a, _)| *a).copied(),
        "right" => gaps.iter().max_by_key(|(_, b)| *b).copied(),
        _ => gaps
            .iter()
            .min_by_key(|(a, b)| (((a + b) / 2) - mid).abs())
            .copied(),
    };
    match picked {
        Some((a, b)) => {
            if let Ok(mut g) = LAST_GAP.lock() {
                *g = Some((a, b));
            }
            GapPick::Fresh(a, b)
        }
        // 图标铺满了：上一次那块还能用就原地不动，否则按区域摆
        None => match last_gap() {
            Some((a, b)) if a >= left && b <= right && b - a >= min_w => GapPick::Keep,
            _ => GapPick::Zone,
        },
    }
}

fn last_gap() -> Option<(i32, i32)> {
    LAST_GAP.lock().ok().and_then(|g| *g)
}

/// 固定分区：左 / 中 / 右，各占任务栏可用宽度的三分之一
#[cfg(windows)]
fn fixed_zone(tb: windows::Win32::Foundation::RECT, pad: i32, pos: &str) -> (i32, i32) {
    let w = tb.right - tb.left - pad * 2;
    let seg = (w / 3).max(160);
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

/// 前台窗口是否铺满了所在显示器（全屏游戏、全屏视频、无边框全屏）。
///
/// 只看"几何覆盖"，不看程序有没有被标记成游戏 —— 用户要的是"全屏时不显示"，
/// 而不只是"我标记过的那个游戏不显示"。浏览器窗口最大化时会避开任务栏，
/// 任务栏那一点上，最上层是不是"别人的"窗口。
///
/// 比"前台窗口矩形和显示器比大小"可靠得多：无边框全屏、DXGI 独占全屏、
/// 把任务栏压住的某些播放器，几何算出来千奇百怪（有的只报客户区、有的带 DPI 虚拟化），
/// 但"任务栏这块地方是不是被盖住了"一问 `WindowFromPoint` 就有答案。
///
/// 两个细节：
/// - `WindowFromPoint` 会跳过 `WS_EX_TRANSPARENT`（点击穿透）的窗口，我们的歌词条正好是
///   穿透的，所以不会自己把自己算成"被盖住"；
/// - 落在任务栏上的可能是个子窗口（任务按钮、XAML 岛），所以要往上找到根窗口再看类名。
#[cfg(windows)]
fn taskbar_covered() -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GA_ROOT, GetAncestor, GetClassNameW, GetWindowThreadProcessId, WindowFromPoint,
    };
    use windows::core::w;

    unsafe {
        let Ok(hwnd) = FindWindowW(w!("Shell_TrayWnd"), None) else {
            return false;
        };
        let mut tb = windows::Win32::Foundation::RECT::default();
        if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut tb).is_err() {
            return false;
        }
        let pt = POINT {
            x: (tb.left + tb.right) / 2,
            y: (tb.top + tb.bottom) / 2,
        };
        let hit = WindowFromPoint(pt);
        if hit.0.is_null() {
            return false;
        }
        let root = GetAncestor(hit, GA_ROOT);
        let root = if root.0.is_null() { hit } else { root };

        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(root, Some(&mut pid));
        if pid == std::process::id() {
            return false;
        }
        let mut buf = [0u16; 128];
        let n = GetClassNameW(root, &mut buf);
        let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        !matches!(
            class.as_str(),
            "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Progman" | "WorkerW" | ""
        )
    }
}

/// 现在该不该藏起来：全屏程序 / 游戏 / 任务栏被盖住。
#[cfg(windows)]
fn screen_blocked() -> bool {
    crate::game::game_is_on() || taskbar_covered() || foreground_covers_screen()
}

/// 盖不满整屏，所以不会被误判。
#[cfg(windows)]
fn foreground_covers_screen() -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect, GWL_STYLE, WS_CAPTION,
    };

    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        // 带标题栏的窗口不可能是"全屏程序"：最大化窗口在 1440p 上只让出任务栏那 48px，
        // 覆盖率也有 96.7%，以前的比例判定会把它当全屏，于是最大化着听歌任务栏歌词就没了。
        // 真正无边框全屏 / 独占全屏都是没有 WS_CAPTION 的。
        if GetWindowLongW(fg, GWL_STYLE) & (WS_CAPTION.0 as i32) != 0 {
            return false;
        }
        // 桌面/任务栏本身不算全屏程序
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf);
        let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        // 只排除"桌面和任务栏"这几个真正不算全屏的壳层。
        // 以前连 `Windows.UI.Core.CoreWindow` 一起排除了，而 UWP 游戏和一些
        // 无边框全屏正好是它 —— 结果游戏铺满屏幕，歌词照样挂在那儿。
        // 开始菜单/通知中心这类浮层不会铺满整块显示器，下面的比例判断会放过它们。
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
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
        // 宽高都要**铺满整块显示器**才算全屏。任务栏还露在外面时最大化窗口会让出一截，
        // 达不到 99%；自动隐藏任务栏那种"铺满"由上面的标题栏判断拦掉。
        cover_w * 100 / mon_w >= 99 && cover_h * 100 / mon_h >= 99
    }
}

/// 用 UI Automation 读出任务栏上所有按钮的矩形，在 [start, end] 里返回最大的连续空白。
#[cfg(windows)]
fn space_gaps(tb: windows::Win32::Foundation::RECT, pad: i32) -> Vec<(i32, i32)> {
    use windows::core::{VARIANT, w};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, TreeScope_Descendants,
    };
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(hwnd) = FindWindowW(w!("Shell_TrayWnd"), None) else { return Vec::new() };
        let Ok(uia) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_ALL) else { return Vec::new() };
        let Ok(root) = uia.ElementFromHandle(hwnd) else { return Vec::new() };
        let Ok(cond) = uia.CreateTrueCondition() else { return Vec::new() };
        let Ok(all) = root.FindAll(TreeScope_Descendants, &cond) else { return Vec::new() };
        let Ok(n) = all.Length() else { return Vec::new() };

        // 收集所有"像按钮"的矩形
        let mut rects: Vec<(i32, i32)> = Vec::new();
        for i in 0..n {
            let Ok(el) = all.GetElement(i) else { continue };
            // 只要真正的按钮/图标。任务栏上还挂着一堆容器元素（TaskbarFrame、任务列表等），
            // 它们的矩形横跨大半条任务栏，混进来就会把空档整片吃掉 —— 表现就是
            // "自动避让了，但歌词还是压在图标上"（走到了降级分支）。
            let ct = el.CurrentControlType().unwrap_or_default();
            if !is_button_type(ct) {
                continue;
            }
            let Ok(r) = el.CurrentBoundingRectangle() else { continue };
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            // 过小的是装饰/分隔
            if w < 8 || h < 8 {
                continue;
            }
            rects.push((r.left, r.right));
        }
        let _ = VARIANT::default();
        let used_n = rects.len();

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

        // 在整条任务栏里扣掉占用段，收集所有空白区间（从左到右）
        let start = tb.left + pad;
        let end = tb.right - pad;
        let mut gaps: Vec<(i32, i32)> = Vec::new();
        let mut cursor = start;
        for (a, b) in used {
            if a > cursor {
                let hi = a.min(end);
                if hi > cursor {
                    gaps.push((cursor, hi));
                }
            }
            cursor = cursor.max(b);
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            gaps.push((cursor, end));
        }
        // 每次识别记一行：读不到按钮（used_n=0）和"读到了但没有空档"要能分开
        log_once(&format!(
            "任务栏歌词：识别到 {used_n} 个图标，空白区间 {gaps:?}"
        ));
        gaps
    }
}

#[cfg(not(windows))]
fn space_gaps(_tb: (), _pad: i32) -> Vec<(i32, i32)> {
    Vec::new()
}
