mod about;
mod autostart;
mod clean;
mod cover;
mod custom_source;
mod fonts;
mod game;
mod logbuf;
mod lyric_engine;
mod lyric_parse;
mod lyrics;
#[cfg(windows)]
mod splash;
#[cfg(not(windows))]
mod splash {
    pub fn show() {}
    pub fn pump() {}
    pub fn close_now() {}
    pub fn close_soon(_after: std::time::Duration) {}
}
mod ncm_enhance;
mod net;
mod season;
mod player;
mod settings_io;
mod startup;
mod tray;
mod tray_lyrics;
mod tray_native;
mod updater;
mod viz;
mod window;

use tauri::{Manager, WindowEvent};

/// 设置页挂载完成 —— 关掉更新时的等待小窗。
///
/// 由前端在 `onMounted` 末尾调用：那一刻窗口已经画出来了，再留 250ms
/// 让首帧上屏，小窗撤掉时不会露出一片白色。
#[tauri::command]
fn splash_done() {
    splash::close_soon(std::time::Duration::from_millis(250));
}

pub fn run() {
    // 注意：**不要**指望 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` 关掉 WebView2 的
    // "遮挡降频"（`CalculateNativeWinOcclusion`）。wry 会自己传 AdditionalBrowserArguments，
    // 环境变量被忽略（实测任务管理器里 webview2 进程的命令行只有 wry 的默认那一串）。
    // 正确做法是别让窗口被遮挡 —— 任务栏歌词靠 `effects::topmost_only` 定期重贴置顶。

    // 更新相关的两个特殊模式必须在所有闸门之前处理：
    // - `--probe-version`：刚下好的 exe 被叫起来报一次自己的版本号
    // - `--apply-update`：等旧进程退出 → 覆盖旧 exe → 启动它
    // 它们都可能是"同一时间存在两个实例"的状态，抢单实例互斥会直接失败。
    let argv: Vec<String> = std::env::args().collect();
    // 更新程序拉起来的这一次：`--updated <旧进程 pid>`，启动后把设置页摆出来，
    // 用户能直接确认版本。
    let upd_pos = argv.iter().position(|a| a == "--updated");
    let just_updated = upd_pos.is_some();
    let old_pid = upd_pos
        .and_then(|i| argv.get(i + 1))
        .and_then(|s| s.parse::<u32>().ok());
    if updater::handle_probe_args(&argv) || updater::handle_apply_args(&argv) {
        return;
    }

    // 更新后第一次启动：先把等待小窗亮出来，再等旧进程退出。
    // 顺序很重要 —— 用户点完「立即重启」后 0.1 秒内就应该有反馈，
    // 而不是对着空桌面猜是不是失败。窗口建在 Tauri 之前，所以必须自己 pump 消息。
    if just_updated {
        splash::show();
    }

    // 旧进程还在退出路上时互斥体还归它，先等它真的没了再抢，
    // 比盲等重试可靠得多（否则用户会看到莫名其妙的"已经在运行"）。
    if let Some(pid) = old_pid {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if !updater::process_alive(pid) {
                break;
            }
            splash::pump();
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    // 两道闸都在 tauri 起来之前：没过闸就直接返回，不写日志、不碰配置文件。
    // 顺序不能反 —— 单实例要先抢，否则第二个进程会跟第一个抢 session.log 和 running.mark。
    let wait = if just_updated {
        std::time::Duration::from_secs(10)
    } else {
        std::time::Duration::ZERO
    };
    if !startup::acquire_single_instance(wait) {
        // 真有一个在跑：小窗留着只会多个白块，收掉再弹提示
        splash::close_now();
        startup::show_already_running();
        return;
    }
    if !startup::check_version_rollback() {
        splash::close_now();
        return;
    }

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            window::set_locked,
            window::toggle_lock_cmd,
            window::apply_board,
            window::set_always_on_top,
            window::open_settings,
            window::minimize_settings,
            tray::tray_menu_state,
            window::close_settings,
            window::quit_app,
            window::set_dragging,
            window::window_logical_pos,
            window::move_window_logical,
            window::peek_board,
            window::reset_board_position,
            window::set_board_parked,
            window::set_glass_always,
            window::set_glass_color,
            window::set_board_alpha,
            window::set_media_clickable,
            window::set_click_delay,
            window::set_pause_hover,
            ncm_enhance::ncm_configure,
            ncm_enhance::ncm_status,
            ncm_enhance::ncm_detect_env,
            ncm_enhance::ncm_install_plugin,
            ncm_enhance::ncm_check_update,
            ncm_enhance::ncm_pick_plugin_dir,
            ncm_enhance::ncm_plugin_location,
            ncm_enhance::ncm_lyric_info,
            ncm_enhance::ncm_report_lyric,
            window::set_media_rects,
            updater::update_discard,
            splash_done,
            about::app_version,
            about::log_build,
            season::season_status,
            about::open_url,
            about::check_update,
            logbuf::export_log,
            logbuf::log_line,
            autostart::get_autostart,
            autostart::set_autostart,
            lyric_engine::lyric_state_get,
            lyric_engine::lyric_engine_configure,
            lyric_engine::lyric_engine_reload,
            window::board_enabled_changed,
            window::board_hide_idle_changed,
            window::toggles_get,
            lyrics::fetch_lyric,
            lyrics::lyric_terms,
            lyrics::set_title_clean,
            custom_source::custom_source_test,
            custom_source::custom_sources_export,
            custom_source::custom_sources_pick_import,
            lyrics::last_candidates,
            lyrics::clear_lyric_cache,
            lyrics::lyric_cache_info,
            lyrics::lyric_cache_prune,
            lyrics::lyric_out_dir,
            lyrics::open_lyric_out_dir,
            lyrics::search_lyrics,
            lyrics::download_lyric,
            player::now_playing,
            player::now_cover,
            player::list_players,
            player::set_player_pref,
            player::media_set,
            player::media_next,
            player::media_prev,
            player::media_seek,
            viz::viz_configure,
            tray_lyrics::tray_apply,
            tray_lyrics::tray_reposition,
            tray_lyrics::tray_set_enabled,
            player::set_player_pin,
            player::set_audio_probe,
            fonts::list_fonts,
            settings_io::settings_path_cmd,
            settings_io::settings_load,
            settings_io::settings_save,
            settings_io::settings_export,
            settings_io::settings_export_dialog,
            settings_io::settings_pick_import,
            settings_io::data_dir_cmd,
            settings_io::open_data_dir,
            settings_io::settings_import_file,
            settings_io::pick_lyric_folder,
            updater::update_download,
            updater::update_cancel,
            updater::update_ready,
            updater::update_apply,
            game::game_set_marked,
            game::game_is_on,
            game::game_foreground,
            game::game_list_processes,
            settings_io::pick_exe_path,
        ])
        .setup(move |app| {
            // 先判断上次有没有正常退出，再开始写这一轮的日志
            logbuf::begin_session();
            install_panic_hook();
            if about::LOG_BUILD {
                logbuf::info("这一版是诊断日志版：会把同步细节写进日志，正常使用即可");
            }
            logbuf::info(&format!(
                "启动 LyricsFloat {}，exe={}",
                about::APP_VERSION,
                std::env::current_exe()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "未知".into())
            ));
            logbuf::info(&format!("设置文件：{}", settings_io::settings_path_cmd()));
            logbuf::info(&format!(
                "系统：{} / {} 位",
                std::env::var("OS").unwrap_or_else(|_| "Windows".into()),
                std::mem::size_of::<usize>() * 8
            ));
            // 上次崩过就问一句要不要导出；线程里弹窗，别卡启动
            logbuf::prompt_crash_if_any();
            window::init_from_settings();
            window::setup(app.handle())?;
            // 刚被更新程序拉起来的：直接把设置页摆出来，让用户看见版本号变了
            if just_updated {
                logbuf::info("更新后首次启动，打开设置页");
                window::open_settings(app.handle().clone());
                // 设置页挂载完会调 splash_done 立刻收掉；
                // 这一条只是兜底，免得前端出问题时小窗永远挂着
                splash::close_soon(std::time::Duration::from_secs(15));
            }
            tray::setup(app.handle())?;
            player::spawn(app.handle().clone());
            ncm_enhance::spawn(app.handle().clone());
            lyric_engine::spawn(app.handle().clone());
            // 上次更新留下的备份/半截文件，启动时清掉
            updater::cleanup();
            // 盯前台窗口，命中用户标记的程序就通知两个窗口
            game::spawn(app.handle().clone());
            // 便携版被挪过位置时，自启登记项里的路径会失效 —— 后台校正一次
            std::thread::spawn(autostart::sync_path);
            Ok(())
        })
        .on_window_event(|win, event| {
            // 设置窗口点关闭 = 藏起来，不退出进程；
            // 词板窗口永远不关（Alt+F4 / 菜单关闭都拦下），它没有重建路径
            if let WindowEvent::CloseRequested { api, .. } = event {
                if win.label() == "settings" {
                    api.prevent_close();
                    window::close_settings(win.app_handle().clone());
                } else if win.label() == "board" {
                    api.prevent_close();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building LyricsFloat")
        .run(|_app, event| {
            // 正常退出：删运行标记，下次启动才不会误判成崩溃
            if let tauri::RunEvent::Exit = event {
                ncm_enhance::shutdown();
                logbuf::info("正常退出");
                logbuf::end_session();
            }
        });
}

/// 崩溃时至少把最后几句话留在磁盘上：panic 默认只打到控制台，release 里看不到。
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "未知位置".into());
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "未知 panic".into()
        };
        logbuf::error(&format!("崩溃：{msg} @ {loc}"));
        default(info);
    }));
}
