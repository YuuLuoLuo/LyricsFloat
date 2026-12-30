use std::sync::atomic::Ordering;

use tauri::{
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Wry,
};

use crate::window::{self, LOCKED};

/// 菜单项的三个开关项句柄：文案要跟着实际状态变，所以存进 app state
struct Items {
    lock: MenuItem<Wry>,
    board: MenuItem<Wry>,
    tray: MenuItem<Wry>,
}

/// 直接用编译进二进制的正式图标（32×32 PNG，和任务栏/开始菜单同一个）
fn tray_icon() -> Image<'static> {
    Image::from_bytes(include_bytes!("../icons/32x32.png"))
        .expect("tray icon png is invalid")
        .to_owned()
}

/// 托盘菜单的两个总开关直接由 Rust 落地（词板 WebView 挂起/关闭时也能用）。
/// 状态同步写回 settings.json，并广播 `toggles-changed` 给活着的窗口；
/// 没活着的窗口下次挂载时用 `toggles_get` 对齐。
fn emit_toggle(app: &AppHandle, what: &str) {
    let board_on = window::BOARD_ON.load(Ordering::Relaxed);
    let tray_on = window::TRAY_ON.load(Ordering::Relaxed);
    let (next_board, next_tray) = if what == "board" {
        let next = !board_on;
        window::BOARD_ON.store(next, Ordering::Relaxed);
        if next {
            let no_track = crate::player::now_playing().is_none();
            let keep_parked = no_track && window::HIDE_IDLE.load(Ordering::Relaxed);
            window::set_board_parked(app.clone(), keep_parked);
        } else {
            window::set_board_parked(app.clone(), true);
        }
        window::refresh_board_suspend(app);
        (next, tray_on)
    } else if what == "tray" {
        let next = !tray_on;
        window::TRAY_ON.store(next, Ordering::Relaxed);
        crate::tray_lyrics::apply_enabled_direct(app, next);
        (board_on, next)
    } else {
        return;
    };
    persist_toggles(next_board, next_tray);
    apply_labels(app, next_board, next_tray);
    let _ = app.emit("toggles-changed", (next_board, next_tray));
}

fn persist_toggles(board_on: bool, tray_on: bool) {
    let Some(text) = crate::settings_io::read_settings() else { return };
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) else { return };
    let Some(obj) = v.as_object_mut() else { return };
    let board = obj
        .entry("board")
        .or_insert_with(|| serde_json::json!({}));
    if let Some(b) = board.as_object_mut() {
        b.insert("on".into(), serde_json::Value::Bool(board_on));
    }
    let tray = obj
        .entry("tray")
        .or_insert_with(|| serde_json::json!({}));
    if let Some(t) = tray.as_object_mut() {
        t.insert("on".into(), serde_json::Value::Bool(tray_on));
    }
    if let Ok(t) = serde_json::to_string(&v) {
        crate::settings_io::write_settings_text(&t);
    }
}

fn apply_labels(app: &AppHandle, board_on: bool, tray_on: bool) {
    if let Some(state) = app.try_state::<Items>() {
        let items: &Items = &state;
        let _ = items
            .board
            .set_text(if board_on { "隐藏歌词面板" } else { "显示歌词面板" });
        let _ = items
            .tray
            .set_text(if tray_on { "关闭任务栏歌词" } else { "开启任务栏歌词" });
    }
    sync_label(app);
}

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    // 初始文案按 settings 读出来的真实状态建，否则开着「隐藏歌词面板」重启后菜单还写「隐藏」
    let board_on = window::BOARD_ON.load(Ordering::Relaxed);
    let tray_on = window::TRAY_ON.load(Ordering::Relaxed);
    let lock = MenuItem::with_id(app, "toggle_lock", "锁定词板", true, None::<&str>)?;
    let board = MenuItem::with_id(
        app,
        "toggle_board",
        if board_on { "隐藏歌词面板" } else { "显示歌词面板" },
        true,
        None::<&str>,
    )?;
    let tray = MenuItem::with_id(
        app,
        "toggle_tray",
        if tray_on { "关闭任务栏歌词" } else { "开启任务栏歌词" },
        true,
        None::<&str>,
    )?;
    let settings = MenuItem::with_id(app, "settings", "打开设置", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &settings,
            &PredefinedMenuItem::separator(app)?,
            &lock,
            &board,
            &tray,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;

    TrayIconBuilder::with_id("main")
        .icon(tray_icon())
        .icon_as_template(false)
        .tooltip("LyricsFloat")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "toggle_lock" => window::toggle_lock(app),
            "toggle_board" => emit_toggle(app, "board"),
            "toggle_tray" => emit_toggle(app, "tray"),
            "settings" => window::open_settings(app.clone()),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            // 双击打开设置，单击**什么都不做**。
            // 单击要是在托盘图标和词板之间反复触发，很容易误触；
            // 锁定 / 开关词板这些都在右键菜单里，单击留空最省心。
            if let TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = event
            {
                window::open_settings(tray.app_handle().clone());
            }
        })
        .build(app)?;

    app.manage(Items { lock, board, tray });
    apply_labels(app, board_on, tray_on);
    Ok(())
}

/// 菜单文案跟着实际状态变，否则永远显示同一个词很迷惑
pub fn sync_label(app: &AppHandle) {
    let Some(tray) = app.tray_by_id("main") else {
        return;
    };
    let locked = LOCKED.load(Ordering::Relaxed);

    if let Some(state) = app.try_state::<Items>() {
        let items: &Items = &state;
        let _ = items.lock.set_text(if locked { "解锁词板" } else { "锁定词板" });
    }

    let _ = tray.set_tooltip(Some(if locked {
        "LyricsFloat · 已锁定"
    } else {
        "LyricsFloat · 悬停显示"
    }));
}

/// 前端把两个总开关的实际状态推过来，菜单文案才不会和界面对不上
#[tauri::command]
pub fn tray_menu_state(app: AppHandle, board_on: bool, tray_on: bool) {
    window::BOARD_ON.store(board_on, Ordering::Relaxed);
    window::TRAY_ON.store(tray_on, Ordering::Relaxed);
    apply_labels(&app, board_on, tray_on);
}
