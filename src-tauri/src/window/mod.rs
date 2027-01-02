pub mod effects;
mod hover;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

/// 锁定：暂停一切悬停响应，词板彻底消失
pub(crate) static LOCKED: AtomicBool = AtomicBool::new(false);
/// 当前是否显形（磨砂 + 可交互）
pub(crate) static REVEALED: AtomicBool = AtomicBool::new(false);
/// 玻璃底色，AABBGGRR（SCA 要的是 ABGR 顺序）
pub(crate) static GLASS_COLOR: AtomicU32 = AtomicU32::new(0x9E_1E1A1A);
/// 「无播放时关闭词板」：词板整个窗口藏起来，连透明的那层都不参与。
/// 和 LOCKED 的区别是锁定时窗口还在（只是隐形），这个是彻底 hide()。
pub(crate) static PARKED: AtomicBool = AtomicBool::new(false);
/// 两个总开关的权威状态（Rust 侧）：托盘直接切换、无播放空闲挂起判定都要用
pub(crate) static BOARD_ON: AtomicBool = AtomicBool::new(true);
pub(crate) static TRAY_ON: AtomicBool = AtomicBool::new(true);
/// 「无播放时关闭词板」：决定无播放且设置窗关闭时是否挂起词板 WebView
pub(crate) static HIDE_IDLE: AtomicBool = AtomicBool::new(true);
/// 词板 WebView 当前是否处于挂起状态
static BOARD_SUSPENDED: AtomicBool = AtomicBool::new(false);
/// 延迟挂起代次：每次状态变化 +1，等待中的挂起线程看到代次变了就放弃
static SUSPEND_GEN: AtomicU64 = AtomicU64::new(0);
/// 隐藏后多久才真正 TrySuspend。TrySuspend 是异步的，若紧接着又恢复（暂停/切歌/重开
/// 网易云），Resume 会和它抢跑，页面就被冻住（音频可视化、歌词全部停住）——
/// 所以短暂停放不挂起，只有持续空闲一段时间才释放内存
const SUSPEND_DELAY_MS: u64 = 2500;
/// 临时显形的截止时刻（epoch ms）。设置页拖宽高时反复刷新，
/// 悬停轮询看到还没过期就不收起 —— 调尺寸时能看清面板的边界。
pub(crate) static PEEK_UNTIL: AtomicU64 = AtomicU64::new(0);
/// 背景常显：锁定或鼠标离开时仍保留玻璃背景（只是点不到）。
/// 关着的时候静止态是"完全透明 + 穿透"，开着就变成"看得见但穿透"。
pub(crate) static GLASS_ALWAYS: AtomicBool = AtomicBool::new(false);
/// 「总在最前」的用户偏好。设置窗在前台时悬停线程要把词板临时降下来，
/// 之后恢复时得知道原来是不是置顶的，所以这份偏好要记在 Rust 这边。
pub(crate) static ALWAYS_TOP: AtomicBool = AtomicBool::new(true);
/// 锁定状态下媒体控件是否可以点。
///
/// 不能靠"整窗不穿透"实现 —— 词板一块区域会挡住下面所有点击，锁定就失去意义了。
/// 真正的做法是窗口照常收消息，但 `WM_NCHITTEST` 只让控件矩形返回 HTCLIENT，
/// 其余返回 HTTRANSPARENT（穿透到下层）。
pub(crate) static MEDIA_CLICKABLE: AtomicBool = AtomicBool::new(false);
/// 锁定可点时的"防误触"延迟（毫秒）：光标停够这么久才让点击落到控件上。
/// 0 = 不延迟（老行为）。
pub(crate) static CLICK_DELAY_MS: AtomicU64 = AtomicU64::new(0);
/// 暂停隐藏后的「悬停恢复」：开着时悬停轮询每拍检测光标（不管锁没锁），
/// 停够 HOVER_PAUSE_MS 后发 `pause-hover` true，离开延迟约 0.6 秒发 false。
pub(crate) static HOVER_PAUSE_ON: AtomicBool = AtomicBool::new(false);
pub(crate) static HOVER_PAUSE_MS: AtomicU64 = AtomicU64::new(1000);
/// 媒体控件在窗口内的物理像素矩形，可以有多块（按钮栏 + 进度条）
pub(crate) static MEDIA_RECTS: Mutex<Vec<(i32, i32, i32, i32)>> = Mutex::new(Vec::new());

#[tauri::command]
pub fn set_media_clickable(on: bool) {
    // 只存开关。窗口是否穿透由悬停线程按"光标在不在控件上"逐拍决定 ——
    // 不能在这里直接把整窗设成可点，那会挡住词板下面所有的点击。
    MEDIA_CLICKABLE.store(on, Ordering::Relaxed);
}

/// 锁定可点的延迟（毫秒）。前端把它和「锁定时可点击」一起下发。
#[tauri::command]
pub fn set_click_delay(ms: u64) {
    CLICK_DELAY_MS.store(ms.min(60_000), Ordering::Relaxed);
}

/// 暂停隐藏的悬停恢复开关与停留时长（毫秒），由词板前端按设置下发。
#[tauri::command]
pub fn set_pause_hover(on: bool, dwell_ms: u64) {
    HOVER_PAUSE_MS.store(dwell_ms.min(30_000), Ordering::Relaxed);
    HOVER_PAUSE_ON.store(on, Ordering::Relaxed);
}

#[tauri::command]
pub fn set_media_rects(rects: Vec<(i32, i32, i32, i32)>) {
    if let Ok(mut g) = MEDIA_RECTS.lock() {
        *g = rects;
    }
}

pub(crate) fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn is_locked() -> bool {
    LOCKED.load(Ordering::Relaxed)
}

/// 按 hex + alpha 更新玻璃色。前端每次改设置都会调。
fn store_glass(hex: &str, alpha: f64) -> u32 {
    let h = hex.trim_start_matches('#');
    let full = if h.len() == 3 {
        h.chars().flat_map(|c| [c, c]).collect::<String>()
    } else {
        h.to_string()
    };
    let n = u32::from_str_radix(&full, 16).unwrap_or(0x1a1a1e);
    let r = ((n >> 16) & 0xff) as u32;
    let g = ((n >> 8) & 0xff) as u32;
    let b = (n & 0xff) as u32;
    let a = ((alpha.clamp(0.0, 1.0) * 255.0).round() as u32) << 24;
    GLASS_COLOR.store(a | (b << 16) | (g << 8) | r, Ordering::Relaxed);
    a | (b << 16) | (g << 8) | r
}

fn board(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("board")
}

/// 统一判定词板 WebView 是否该挂起：
/// - 歌词面板总开关关了 → 挂起；
/// - 无播放空闲（开着「无播放时关闭词板」且词板已停放/隐藏）且设置窗没打开 → 挂起；
/// - 开始播放 / 打开设置窗 / 托盘或设置重新打开面板时恢复。
fn should_suspend_board(app: &AppHandle) -> bool {
    if !BOARD_ON.load(Ordering::Relaxed) {
        return true;
    }
    let settings_visible = app
        .get_webview_window("settings")
        .map(|w| w.is_visible().unwrap_or(false))
        .unwrap_or(false);
    !settings_visible
        && HIDE_IDLE.load(Ordering::Relaxed)
        && PARKED.load(Ordering::Relaxed)
        && crate::player::now_playing().is_none()
}

pub(crate) fn refresh_board_suspend(app: &AppHandle) {
    let Some(win) = board(app) else { return };
    if should_suspend_board(app) {
        // 已经挂起 / 已有等待中的挂起线程就什么都不做
        if BOARD_SUSPENDED.load(Ordering::SeqCst) {
            return;
        }
        let gen = SUSPEND_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let app2 = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(SUSPEND_DELAY_MS));
            if SUSPEND_GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            if !should_suspend_board(&app2) {
                return;
            }
            let Some(win) = board(&app2) else { return };
            if !BOARD_SUSPENDED.swap(true, Ordering::SeqCst) {
                set_webview_suspended(&win, true);
                crate::logbuf::info("词板 WebView 挂起（释放内存）");
            }
        });
    } else {
        // 取消尚未执行的挂起，并恢复已挂起的页面
        SUSPEND_GEN.fetch_add(1, Ordering::SeqCst);
        if BOARD_SUSPENDED.swap(false, Ordering::SeqCst) {
            set_webview_suspended(&win, false);
            crate::logbuf::info("词板 WebView 恢复运行");
        }
    }
}

pub(crate) fn note_track_presence(app: &AppHandle, _has_track: bool) {
    refresh_board_suspend(app);
}

/// 从 settings.json 读启动时需要的子集（两个总开关、无播放关闭开关）。
/// 读不到就用默认值；之后由前端命令/托盘切换覆盖。
pub(crate) fn init_from_settings() {
    let Some(text) = crate::settings_io::read_settings() else { return };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return };
    if let Some(b) = v.get("board").and_then(|x| x.get("on")).and_then(|x| x.as_bool()) {
        BOARD_ON.store(b, Ordering::Relaxed);
    }
    if let Some(t) = v.get("tray").and_then(|x| x.get("on")).and_then(|x| x.as_bool()) {
        TRAY_ON.store(t, Ordering::Relaxed);
    }
    if let Some(h) = v
        .get("behavior")
        .and_then(|x| x.get("hideWhenIdle"))
        .and_then(|x| x.as_bool())
    {
        HIDE_IDLE.store(h, Ordering::Relaxed);
    }
}

#[tauri::command]
pub fn board_enabled_changed(app: AppHandle, on: bool) {
    BOARD_ON.store(on, Ordering::Relaxed);
    refresh_board_suspend(&app);
}

#[tauri::command]
pub fn board_hide_idle_changed(app: AppHandle, hide: bool) {
    HIDE_IDLE.store(hide, Ordering::Relaxed);
    // 关掉「无播放时关闭词板」：词板若正因无播放停放着，立刻放出来。
    // 词板 WebView 挂起时前端 watch 不会跑，只靠同步会一直不出现；打开开关不在这里收，
    // 仍交给词板前端防抖（避免短时间 hide/show 与 WebView 挂起抢跑）。
    if !hide
        && PARKED.load(Ordering::Relaxed)
        && BOARD_ON.load(Ordering::Relaxed)
        && !crate::game::game_hides_board()
    {
        set_board_parked(app.clone(), false);
    }
    refresh_board_suspend(&app);
}

/// 两个总开关的当前权威状态（前端挂载时同步一次）
#[tauri::command]
pub fn toggles_get() -> (bool, bool) {
    (
        BOARD_ON.load(Ordering::Relaxed),
        TRAY_ON.load(Ordering::Relaxed),
    )
}

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    let win = board(app).expect("board window not declared in tauri.conf.json");

    // 静止态：完全透明、鼠标穿透。
    // 圆角交给 DWM（固定 8px，等同上一版"圆角数值 0"时的观感）——
    // 亚克力是 DWM 画的，CSS 圆角裁不掉它，只有窗口级圆角能一起裁干净。
    effects::set_transparent_background(&win);
    effects::disable_glass(&win);
    // 圆角改由窗口区域裁（DWM 的窗口级圆角会附带一层投影，
    // 静止态全透明时那层阴影就浮在桌面上）
    effects::set_system_corner(&win, false);
    effects::strip_window_border(&win);
    effects::apply_round_region(&win);
    // 不要标题：tao 会给无边框窗口留着 CAPTION 样式位，
    // DWM 会照着窗口标题在左上角画出软件名的字
    let _ = win.set_title("");
    effects::set_click_through(&win, true);
    // tao 建窗口时把 WS_CAPTION 一起写进了 GWL_STYLE，这里先摘干净，
    // 之后由悬停轮询盯着（tao 每次改标志都会把它塞回来）
    effects::strip_caption(&win, false);
    // 终极保险：子类化 WM_NCCALCSIZE，整窗永远是客户区。
    // 光摘样式位不够 —— DWM 画出来的标题栏帧在样式干净后没人重算，
    // 会一直留到下次 resize。非客户区为 0 就永远没地方画。
    effects::subclass_frameless(&win, true);

    if let Some(settings_win) = app.get_webview_window("settings") {
        effects::set_transparent_background(&settings_win);
        effects::set_system_corner(&settings_win, true);
        effects::strip_window_border(&settings_win);
        // 设置窗的标题栏是自绘的，同样不需要系统那份
        effects::strip_caption(&settings_win, true);
        effects::ensure_settings_style(&settings_win);
        effects::subclass_frameless(&settings_win, false);
    }

    // 任务管理器 / 任务栏里，每个窗口的图标取的是窗口自己的 WM_SETICON；
    // 不设就显示 Windows 那个"没有图标"的通用方块，于是同组里图标五花八门。
    // 统一挂上 exe 里那份资源图标（default_window_icon 在 Windows 上就是它）。
    for label in ["board", "settings"] {
        if let Some(w) = app.get_webview_window(label) {
            apply_window_icon(app, &w);
        }
    }

    // 前端拿到位置后自己 show；这里兜底，避免前端异常时窗口永远不出现
    {
        let win = win.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            // 停放（无播放时关闭词板）本来就是"窗口不该在"，
            // 这里再 show 一次会把隐藏好的窗口拽回来，还是不带穿透样式的那种 ——
            // 表现就是词板突然出现、并且那块区域点不穿。
            if PARKED.load(Ordering::Relaxed) || LOCKED.load(Ordering::Relaxed) {
                return;
            }
            if !win.is_visible().unwrap_or(true) {
                let _ = win.show();
            }
        });
    }

    // 窗口几何与缩放是排查"位置不对/尺寸不对/边缘有缝"的第一手资料
    if let (Ok(pos), Ok(size), Ok(scale)) =
        (win.outer_position(), win.outer_size(), win.scale_factor())
    {
        crate::logbuf::info(&format!(
            "词板窗口：{}x{} @({}, {}) 缩放 {:.0}%",
            size.width,
            size.height,
            pos.x,
            pos.y,
            scale * 100.0
        ));
    }
    crate::logbuf::info("窗口就绪：board + settings");
    hover::spawn(app.clone(), win);
    Ok(())
}

/// 给窗口挂上 exe 资源里的图标，让任务管理器/任务栏里同一组窗口长得一样
fn apply_window_icon(app: &AppHandle, win: &WebviewWindow) {
    if let Some(icon) = app.default_window_icon().cloned() {
        let _ = win.set_icon(icon);
    }
}

fn reveal_on(win: &WebviewWindow) {
    crate::logbuf::info("悬停显形");
    effects::enable_glass(win, GLASS_COLOR.load(Ordering::Relaxed));
    effects::set_click_through(win, false);
    effects::strip_caption(win, false);
}

fn reveal_off(win: &WebviewWindow) {
    crate::logbuf::info("悬停收起");
    let always = GLASS_ALWAYS.load(Ordering::Relaxed);
    if always {
        // 背景常显：关掉亚克力会让 CSS 背景失去系统模糊底衬，看起来像一块死色块
        effects::enable_glass(win, GLASS_COLOR.load(Ordering::Relaxed));
    } else {
        effects::disable_glass(win);
    }
    // 媒体控件的局部可点由悬停线程按光标位置处理，这里统一先穿透
    effects::set_click_through(win, true);
    effects::strip_caption(win, false);
}

/// 背景常显开关。关掉时要立刻把窗口收回去，否则会留一块看不见的"幽灵"背景。
#[tauri::command]
pub fn set_glass_always(app: AppHandle, on: bool) {
    GLASS_ALWAYS.store(on, Ordering::Relaxed);
    crate::logbuf::info(if on { "背景常显：开" } else { "背景常显：关" });
    let Some(win) = board(&app) else { return };
    if PARKED.load(Ordering::Relaxed) {
        return;
    }
    if REVEALED.load(Ordering::Relaxed) {
        // 显形中：什么都不用改，悬停轮询会按新状态维持
        return;
    }
    reveal_off(&win);
}

/// 锁定事件负载。
///
/// `forced` 必须一起送出去：前端只有知道"这次不是我点的"，
/// 才能决定要不要把新状态写回用户偏好 —— 游戏模式的自动锁定
/// 写回去，退出游戏后词板就一直锁着；不写，又会让用户觉得"锁了又忘"。
#[derive(Clone, serde::Serialize)]
pub struct LockEvent {
    pub locked: bool,
    pub forced: bool,
}

/// 托盘 / 快捷键共用：切换锁定（用户操作，forced = false）
pub fn toggle_lock(app: &AppHandle) {
    set_lock_state(app, !is_locked(), false);
}

pub fn set_lock_state(app: &AppHandle, next: bool, forced: bool) {
    crate::logbuf::info(if next { "锁定词板" } else { "解锁词板" });
    LOCKED.store(next, Ordering::Relaxed);
    if next {
        REVEALED.store(false, Ordering::Relaxed);
        if let Some(win) = board(app) {
            reveal_off(&win);
        }
    } else if PARKED.load(Ordering::Relaxed) {
        // 开着「无播放时关闭词板」时解锁：窗口本来就该继续藏着。
        // 但 hide/show 会被 tao 顺手改样式，所以这里再按一次"藏 + 穿透"，
        // 免得解锁把词板连带渲染出来、还挡住下面那块区域的点击。
        if let Some(win) = board(app) {
            effects::disable_glass(&win);
            effects::set_click_through(&win, true);
            let _ = win.hide();
            crate::logbuf::info("解锁时词板处于停用状态，保持隐藏");
        }
    }
    let _ = app.emit(
        "locked-changed",
        LockEvent {
            locked: next,
            forced,
        },
    );
    crate::tray::sync_label(app);
}

#[tauri::command]
pub fn set_locked(app: AppHandle, locked: bool, forced: Option<bool>) {
    set_lock_state(&app, locked, forced.unwrap_or(false));
}

#[tauri::command]
pub fn toggle_lock_cmd(app: AppHandle) -> bool {
    let next = !is_locked();
    set_lock_state(&app, next, false);
    next
}

/// 只换玻璃颜色，不碰尺寸。
///
/// 「从封面取色」每换一首歌都要改颜色，走 `apply_board` 会连带 `resize_exact` ——
/// tao 的尺寸调用会把整份窗口样式重写一遍，换歌时闪一下就是那么来的。
#[tauri::command]
pub fn set_glass_color(app: AppHandle, tint: String, alpha: f64) {
    store_glass(&tint, alpha);
    let Some(win) = board(&app) else { return };
    if REVEALED.load(Ordering::Relaxed) || GLASS_ALWAYS.load(Ordering::Relaxed) {
        effects::enable_glass(&win, GLASS_COLOR.load(Ordering::Relaxed));
    }
}

/// 整窗不透明度（游戏模式的「词板不透明度」，1~255）。
///
/// 走窗口 alpha 而不是 CSS opacity：词板开着「背景常显」时底下是系统亚克力，
/// CSS 只能让玻璃层更透，露出来的还是那块亚克力 —— 看起来反而更实。
#[tauri::command]
pub fn set_board_alpha(app: AppHandle, alpha: u8) {
    let Some(win) = board(&app) else { return };
    effects::set_board_alpha(&win, alpha);
}

/// 尺寸 + 玻璃色，一次性下发。设置页拖滑块时高频调用。
#[tauri::command]
pub fn apply_board(app: AppHandle, width: f64, height: f64, tint: String, alpha: f64) {
    store_glass(&tint, alpha);
    let Some(win) = board(&app) else { return };
    resize_exact(&win, width, height);
    // 显形中用新颜色重刷一次，否则要等下次悬停
    if REVEALED.load(Ordering::Relaxed) {
        effects::enable_glass(&win, GLASS_COLOR.load(Ordering::Relaxed));
    }
}

/// 按逻辑尺寸设置窗口，并用真实缩放系数校准一次。
///
/// `set_size(LogicalSize)` 在部分 DPI 组合下换算出的物理像素会偏小，
/// 表现就是"设置里写 380 高、窗口只有 300 高" ——
/// 前排数按 380 算，实际只放得下 300，歌词自然就偏下被切。
fn resize_exact(win: &WebviewWindow, width: f64, height: f64) {
    crate::logbuf::info(&format!("调整尺寸：{}x{}（逻辑）", width, height));
    let _ = win.set_size(tauri::LogicalSize::new(width, height));

    let Ok(scale) = win.scale_factor() else { return };
    let want_w = (width * scale).round();
    let want_h = (height * scale).round();
    if let Ok(inner) = win.inner_size() {
        let off = (inner.width as f64 - want_w).abs() > 2.0
            || (inner.height as f64 - want_h).abs() > 2.0;
        if off {
            let _ = win.set_size(tauri::PhysicalSize::new(want_w, want_h));
        }
    }
    // set_size 之后 tao 也会重写样式，顺手把标题栏摘掉
    effects::strip_caption(win, false);
    // 尺寸变了形状还是旧区域，必须按新尺寸重裁一次。
    // set_size 是异步生效的，立刻量还是旧尺寸，所以稍后补一次。
    effects::apply_round_region(win);
    let later = win.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(90));
        effects::apply_round_region(&later);
    });
}

/// 置顶只作用于词板；设置窗口永远是普通窗口
#[tauri::command]
pub fn set_always_on_top(app: AppHandle, on: bool) {
    ALWAYS_TOP.store(on, Ordering::Relaxed);
    if let Some(win) = board(&app) {
        let _ = win.set_always_on_top(on);
        effects::strip_caption(&win, false);
    }
}

#[tauri::command]
pub fn open_settings(app: AppHandle) {
    let Some(win) = app.get_webview_window("settings") else {
        return;
    };
    let was_fg = effects::is_foreground(&win);
    // 关闭设置时 WebView 被挂起了：先恢复，否则页面不刷新
    if !was_fg {
        set_webview_suspended(&win, false);
    }
    crate::logbuf::info(if was_fg {
        "打开设置（已在前台，重新抬到最前）"
    } else {
        "打开设置"
    });
    // 不再因为 is_foreground 提前 return：这个判断只说明系统认为它是前台，
    // 窗口仍可能被别的窗口压在后面（此时点击任务栏/窗口也不会把它抬起来）。
    // 每次都走一遍 bring_to_front，把它排到非置顶窗口最前。
    effects::bring_to_front(&win);
    // show 会让 tao 重写一次窗口样式，标题栏与任务栏样式位要再补一次
    // （保留最小化位，否则任务栏点一下没反应）
    effects::strip_caption(&win, true);
    effects::ensure_settings_style(&win);
    let _ = win.set_focus();
    // 通知设置页：用户把设置打开了（前端据此检查一次本体与插件更新）
    if !was_fg {
        let _ = win.emit("settings-shown", ());
    }
    refresh_board_suspend(&app);
}

/// 最小化到任务栏（前端那个「最小化」按钮走这里，不要用 JS 的 minimize）
#[tauri::command]
pub fn minimize_settings(app: AppHandle) {
    if let Some(win) = app.get_webview_window("settings") {
        effects::minimize_to_taskbar(&win);
    }
}

#[tauri::command]
pub fn close_settings(app: AppHandle) {
    let Some(win) = app.get_webview_window("settings") else {
        crate::logbuf::warn("关闭设置：找不到设置窗口");
        return;
    };
    let was = win.is_visible().unwrap_or(false);
    let _ = win.hide();
    if win.is_visible().unwrap_or(false) {
        // hide() 没生效（拖动/尺寸循环里调用时会发生），直接走 Win32
        crate::logbuf::warn("关闭设置：hide() 未生效，改用 ShowWindow(SW_HIDE)");
        effects::force_hide(&win);
    } else {
        crate::logbuf::info(&format!("关闭设置（原来可见={was}）"));
    }
    // 设置窗口藏起来后挂起 WebView：页面停止跑定时器，内存释放一截
    if was {
        set_webview_suspended(&win, true);
    }
    refresh_board_suspend(&app);
}

#[tauri::command]
pub fn quit_app(app: AppHandle) {
    app.exit(0);
}

/// 拖动期间保持显形，避免拖动中玻璃闪退
#[tauri::command]
pub fn set_dragging(app: AppHandle, on: bool) {
    if on {
        if let Some(win) = board(&app) {
            REVEALED.store(true, Ordering::Relaxed);
            reveal_on(&win);
            let _ = app.emit("hover-changed", true);
        }
    }
}

/// 窗口当前位置（逻辑坐标），手动拖动的起点
#[tauri::command]
pub fn window_logical_pos(win: WebviewWindow) -> (f64, f64) {
    let scale = win.scale_factor().unwrap_or(1.0).max(0.01);
    match win.outer_position() {
        Ok(p) => (p.x as f64 / scale, p.y as f64 / scale),
        Err(_) => (0.0, 0.0),
    }
}

/// 手动拖动：按逻辑坐标移动窗口。
///
/// 刻意不用 tao 的 `drag_window` / `start_dragging` —— 它靠
/// `SendMessage(WM_NCLBUTTONDOWN, HTCAPTION)` 冒充"按住标题栏拖动"，
/// DWM 会因此画出一条标题栏帧。那条帧画出来之后样式位是干净的，
/// 轮询里的 strip_caption 没有变化可清、也不会触发框架重算，
/// 于是"点一下词板就冒出一条标题栏"，要等到下次 resize（调整设置）才消失。
/// 改成前端回传屏幕坐标、这里 SetWindowPos 跟着走，从源头不碰非客户区。
#[tauri::command]
pub fn move_window_logical(win: WebviewWindow, x: f64, y: f64) {
    let _ = win.set_position(tauri::LogicalPosition::new(x, y));
}

/// 让词板临时显形 ms 毫秒（设置页调宽高时用，连续调用会把截止时间往后推）。
/// 锁定状态下不显形：锁了就该彻底消失。
#[tauri::command]
pub fn peek_board(app: AppHandle, ms: u64) {
    PEEK_UNTIL.store(now_ms() + ms.min(5000), Ordering::Relaxed);
    if is_locked() || PARKED.load(Ordering::Relaxed) {
        return;
    }
    let Some(win) = board(&app) else { return };
    if !REVEALED.swap(true, Ordering::Relaxed) {
        reveal_on(&win);
        let _ = app.emit("hover-changed", true);
    }
}

/// 把 WebView2 挂起 / 恢复。
///
/// 只是 hide() 窗口时 WebView2 进程依然常驻（整组 200MB+ 不降），所以窗口不可见时
/// 顺手把 WebView 设为不可见并 TrySuspend：页面停止渲染与定时器、内存降到低档；
/// 重新显示前必须 Resume + 设回可见，否则页面不刷新。
#[cfg(windows)]
fn set_webview_suspended(win: &WebviewWindow, suspend: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2_19, ICoreWebView2_3,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use webview2_com::TrySuspendCompletedHandler;
    use windows_core::Interface;
    let r = win.with_webview(move |wv| {
        let controller = wv.controller();
        unsafe {
            let _ = controller.SetIsVisible(!suspend);
            let core: ICoreWebView2 = match controller.CoreWebView2() {
                Ok(c) => c,
                Err(_) => return,
            };
            if let Ok(c3) = core.cast::<ICoreWebView2_3>() {
                if suspend {
                    let handler = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
                    let _ = c3.TrySuspend(&handler);
                } else {
                    let _ = c3.Resume();
                    // TrySuspend 是异步的：极端情况下它刚完成挂起、把 Resume 吃掉，
                    // 这里再确认并补一次，否则页面会停在冻结态
                    let mut sus = windows_core::BOOL(0);
                    if c3.IsSuspended(&mut sus).is_ok() && sus.as_bool() {
                        let _ = c3.Resume();
                    }
                }
            }
            if let Ok(c19) = core.cast::<ICoreWebView2_19>() {
                let _ = c19.SetMemoryUsageTargetLevel(if suspend {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                } else {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                });
            }
        }
    });
    if let Err(e) = r {
        crate::logbuf::warn(&format!("WebView 挂起/恢复调用失败：{e}"));
    }
}

#[cfg(not(windows))]
fn set_webview_suspended(_win: &WebviewWindow, _suspend: bool) {}

/// 「无播放时关闭词板」的落地：true = 整个窗口藏起来（连隐形层都不占）。
/// 锁定时窗口本来就不可见，这里只是把 show/hide 对上去。
#[tauri::command]
pub fn set_board_parked(app: AppHandle, parked: bool) {
    PARKED.store(parked, Ordering::Relaxed);
    let Some(win) = board(&app) else { return };
    if parked {
        if REVEALED.swap(false, Ordering::Relaxed) {
            let _ = app.emit("hover-changed", false);
        }
        // 先关掉玻璃再藏，免得下次 show 时闪一帧亚克力
        effects::disable_glass(&win);
        // 藏之前也把穿透补齐：万一 show 被别的路径抢先调用，
        // 至少窗口不是"挡住点击"的状态
        effects::set_click_through(&win, true);
        let _ = win.hide();
        crate::logbuf::info("词板已隐藏（无播放/无歌词）");
    } else {
        // 恢复显示：先取消挂起状态（含等待中的挂起线程），再 Resume + show
        SUSPEND_GEN.fetch_add(1, Ordering::SeqCst);
        BOARD_SUSPENDED.store(false, Ordering::SeqCst);
        set_webview_suspended(&win, false);
        let _ = win.show();
        // show() 会让 tao 整份重写 GWL_STYLE / GWL_EXSTYLE，
        // WS_EX_LAYERED | WS_EX_TRANSPARENT 会被抹掉 —— 这里立刻补回来，
        // 否则恢复显示的一瞬间窗口会挡住点击（锁定时还会看见它）
        effects::strip_caption(&win, false);
        effects::set_click_through(&win, !REVEALED.load(Ordering::Relaxed));
        if !REVEALED.load(Ordering::Relaxed) {
            effects::disable_glass(&win);
        }
        apply_window_icon(&app, &win);
        crate::logbuf::info("词板恢复显示");
    }
    refresh_board_suspend(&app);
}

/// 把词板挪回主屏顶部居中 —— 拖到屏幕外面之后唯一的找回手段。
/// 顺手显形一下让人看见它落在哪（锁定状态下不打扰），
/// 返回新的物理坐标，前端拿去覆盖记住的位置。
#[tauri::command]
pub fn reset_board_position(app: AppHandle) -> Option<(f64, f64)> {
    let win = board(&app)?;
    let mon = win.primary_monitor().ok().flatten()?;
    let msize = mon.size();
    let mpos = mon.position();
    // 拿到的是物理像素，和 set_position 用的是同一套坐标
    let win_size = win.outer_size().ok()?;
    let gap = 16.0;
    let x = (mpos.x as f64 + (msize.width as f64 - win_size.width as f64) / 2.0)
        .max(mpos.x as f64 + gap);
    // 竖直方向放屏幕顶部 8% 处，和默认摆放一致
    let y = mpos.y as f64 + (msize.height as f64 * 0.08).round();

    crate::logbuf::info(&format!("词板位置重置 → ({:.0}, {:.0})", x, y));
    let pos = tauri::PhysicalPosition::new(x.round() as i32, y.round() as i32);
    let _ = win.set_position(pos);
    // set_position 同样会让 tao 重写样式，标题栏再摘一次
    effects::strip_caption(&win, false);
    peek_board(app.clone(), 1600);
    Some((pos.x as f64, pos.y as f64))
}
