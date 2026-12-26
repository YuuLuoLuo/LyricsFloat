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

/// 菜单里"歌词面板 / 任务栏歌词"的开关**不在 Rust 里判**：
/// 设置只有一个真源（前端 store），这里只把点击转成一次 intent 送过去，
/// 由词板窗口按当前设置取反、落盘、再调后端应用。
fn emit_toggle(app: &AppHandle, what: &str) {
    // 面板和任务栏都关着时词板 WebView 被挂起释放内存了：先恢复再发事件，
    // 否则它收不到托盘菜单的切换
    window::resume_board_webview(app);
    // 只发给词板窗口：它是设置的那一份真源，落盘和应用都在那边做。
    // 两个窗口都发就会各自取反、各自落盘，来回打架。
    let _ = app.emit_to("board", "tray-toggle", what.to_string());
}

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    let lock = MenuItem::with_id(app, "toggle_lock", "锁定词板", true, None::<&str>)?;
    let board = MenuItem::with_id(app, "toggle_board", "隐藏歌词面板", true, None::<&str>)?;
    let tray = MenuItem::with_id(app, "toggle_tray", "关闭任务栏歌词", true, None::<&str>)?;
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
    sync_label(app);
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
    if let Some(state) = app.try_state::<Items>() {
        let items: &Items = &state;
        let _ = items
            .board
            .set_text(if board_on { "隐藏歌词面板" } else { "显示歌词面板" });
        let _ = items
            .tray
            .set_text(if tray_on { "关闭任务栏歌词" } else { "开启任务栏歌词" });
    }
    sync_label(&app);
}
