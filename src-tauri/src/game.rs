//! 游戏模式：盯着前台窗口，命中用户标记过的程序时通知两个窗口。
//!
//! 判定放在 Rust 而不用前端轮询，有两个原因：
//! 1. 词板和设置是两个进程内的两个 webview，各轮询一遍纯属浪费；
//! 2. 只有 Rust 能直接拿前台窗口的进程路径，前端既拿不到也没必要拿。
//!
//! 标记列表由前端推过来（和「播放来源」同一套做法），退出软件后自然保留 ——
//! 它存在 settings.json 里。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

#[derive(Clone, Serialize)]
pub struct GameEvent {
    /// 当前前台是不是"标记过的游戏"
    pub on: bool,
    pub path: String,
    pub name: String,
    /// 这个程序是否在"开启时关闭词板"的子列表里
    pub hide: bool,
}

#[derive(Clone, Serialize)]
pub struct ForegroundInfo {
    pub path: String,
    pub name: String,
    pub title: String,
}

/// 标记过的程序（完整路径，统一小写做比较）
static MARKED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// 其中要求在运行时关闭词板的那部分
static HIDE: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// 其中要求在运行时关闭任务栏歌词的那部分（生效值已在前端算好，含全局继承）
static TRAY_HIDE: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// 当前命中的前台程序（小写完整路径），没命中就是空串
static CUR: Mutex<String> = Mutex::new(String::new());
/// 当前是否处于游戏模式（给别的地方查询用）
static ON: AtomicBool = AtomicBool::new(false);
/// 最近一次"不是本软件"的前台程序。
///
/// 用户要标记一个游戏，得先把设置页点出来 —— 那一刻前台是**我们自己**，
/// 光看 GetForegroundWindow 只会拿到 LyricsFloat.exe。这里记住切过来之前是谁，
/// 设置页就显示它。
static LAST_OTHER: Mutex<Option<ForegroundInfo>> = Mutex::new(None);

/// 前台窗口是不是本进程（设置页 / 词板）
fn is_self(path: &str) -> bool {
    std::env::current_exe()
        .ok()
        .map(|p| lower(&p.to_string_lossy()) == lower(path))
        .unwrap_or(false)
}

fn lower(s: &str) -> String {
    s.replace('/', "\\").to_lowercase()
}

/// 前端在设置变化时推一次全量列表。
#[tauri::command]
pub fn game_set_marked(marked: Vec<String>, hide: Vec<String>, tray_hide: Vec<String>) {
    let marked: Vec<String> = marked.iter().map(|s| lower(s)).filter(|s| !s.is_empty()).collect();
    let hide: Vec<String> = hide.iter().map(|s| lower(s)).filter(|s| !s.is_empty()).collect();
    let tray_hide: Vec<String> =
        tray_hide.iter().map(|s| lower(s)).filter(|s| !s.is_empty()).collect();
    if let Ok(mut g) = MARKED.lock() {
        *g = marked;
    }
    if let Ok(mut g) = HIDE.lock() {
        *g = hide;
    }
    if let Ok(mut g) = TRAY_HIDE.lock() {
        *g = tray_hide;
    }
    crate::logbuf::info("游戏模式：标记列表已更新");
}

#[tauri::command]
pub fn game_is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// 当前这个游戏要不要关掉任务栏歌词。
///
/// 和 `game_is_on` 分开：游戏模式本身不关任务栏歌词（默认还留着），
/// 只有用户在全局或单个程序上勾了「关闭任务栏歌词」才关。
/// 当前游戏是否要求关闭词板（和 game_hides_tray 同一套判定）。
pub fn game_hides_board() -> bool {
    if !ON.load(Ordering::Relaxed) {
        return false;
    }
    let cur = CUR.lock().map(|g| g.clone()).unwrap_or_default();
    if cur.is_empty() {
        return false;
    }
    HIDE.lock().map(|g| g.iter().any(|x| *x == cur)).unwrap_or(false)
}

pub fn game_hides_tray() -> bool {
    if !ON.load(Ordering::Relaxed) {
        return false;
    }
    let cur = CUR.lock().map(|g| g.clone()).unwrap_or_default();
    if cur.is_empty() {
        return false;
    }
    TRAY_HIDE.lock().map(|g| g.iter().any(|x| *x == cur)).unwrap_or(false)
}

/// 当前前台窗口属于哪个程序（设置页"标记当前程序"用）。
/// 前台是本软件自己时，返回切过来之前的那个程序。
#[tauri::command]
pub fn game_foreground() -> Option<ForegroundInfo> {
    match foreground_app() {
        Some(f) if !is_self(&f.path) => Some(f),
        _ => LAST_OTHER.lock().ok().and_then(|g| g.clone()),
    }
}

/// 当前有可见窗口的程序（去重，按文件名排序）。设置页下拉列表用。
///
/// 只收「可见 + 有标题」的顶层窗口：托盘宿主、隐藏消息窗一大堆，
/// 全列出来用户反而找不到要标记的那个。
#[tauri::command]
pub async fn game_list_processes() -> Vec<ForegroundInfo> {
    tauri::async_runtime::spawn_blocking(visible_processes)
        .await
        .unwrap_or_default()
}

/// 开始盯前台窗口。900ms 一次：人眼能接受，CPU 开销可以忽略。
pub fn spawn(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last: Option<GameEvent> = None;
        loop {
            std::thread::sleep(Duration::from_millis(900));
            let fg = foreground_app();
            // 记下"最近一个不是自己的前台程序"，给设置页显示用
            if let Some(f) = &fg {
                if !is_self(&f.path) {
                    if let Ok(mut g) = LAST_OTHER.lock() {
                        *g = Some(f.clone());
                    }
                }
            }
            // 命中判定只认真正的当前前台：切到本软件就算离开游戏
            let fg = fg.filter(|f| !is_self(&f.path));
            let ev = match fg {
                Some(fg) => {
                    let key = lower(&fg.path);
                    let hit = MARKED.lock().map(|g| g.iter().any(|x| *x == key)).unwrap_or(false);
                    if hit {
                        if let Ok(mut g) = CUR.lock() {
                            *g = key.clone();
                        }
                        let hide = HIDE.lock().map(|g| g.iter().any(|x| *x == key)).unwrap_or(false);
                        GameEvent {
                            on: true,
                            path: fg.path,
                            name: fg.name,
                            hide,
                        }
                    } else {
                        if let Ok(mut g) = CUR.lock() {
                            g.clear();
                        }
                        off()
                    }
                }
                None => {
                    if let Ok(mut g) = CUR.lock() {
                        g.clear();
                    }
                    off()
                }
            };

            let changed = match &last {
                None => true,
                Some(p) => p.on != ev.on || p.path != ev.path || p.hide != ev.hide,
            };
            if !changed {
                continue;
            }
            ON.store(ev.on, Ordering::Relaxed);
            crate::logbuf::info(&format!(
                "游戏模式：{}（{}{}）",
                if ev.on { "开" } else { "关" },
                if ev.name.is_empty() { "无前台程序" } else { &ev.name },
                if ev.hide { "，关闭词板" } else { "" }
            ));
            last = Some(ev.clone());
            let _ = app.emit("game-mode", ev);
        }
    });
}

fn off() -> GameEvent {
    GameEvent {
        on: false,
        path: String::new(),
        name: String::new(),
        hide: false,
    }
}

/// 取窗口标题，**必须带超时**。
///
/// `GetWindowTextW` 对别的进程的窗口是「发 WM_GETTEXT 然后等对方处理」，
/// 对方（播放器这类 Electron 应用）一忙就把我们卡住，顺手把它的消息队列也搅乱 ——
/// 实测每 900ms 干一次，能让网易云的 SMTC 暂停延迟掉到 6~10 秒。
/// `SendMessageTimeoutW` 只等 60ms，等不到就当没有标题。
#[cfg(windows)]
fn window_title(hwnd: windows::Win32::Foundation::HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_GETTEXT,
    };

    unsafe {
        let mut buf = [0u16; 256];
        let mut out: usize = 0;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            windows::Win32::Foundation::WPARAM(buf.len()),
            windows::Win32::Foundation::LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            60,
            Some(&mut out as *mut usize as *mut _),
        );
        if ok.0 == 0 || out == 0 {
            return String::new();
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }
}

#[cfg(windows)]
fn app_of_window(
    hwnd: windows::Win32::Foundation::HWND,
    want_title: bool,
) -> Option<ForegroundInfo> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    unsafe {
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let got = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        if got.is_err() || len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);

        // 轮询路径一律不读标题：那条路每 900ms 跑一次，碰一下对方窗口就够了
        let title = if want_title { window_title(hwnd) } else { String::new() };

        let name = path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_string();
        Some(ForegroundInfo { path, name, title })
    }
}

#[cfg(windows)]
fn foreground_app() -> Option<ForegroundInfo> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    app_of_window(unsafe { GetForegroundWindow() }, false)
}

#[cfg(windows)]
fn visible_processes() -> Vec<ForegroundInfo> {
    use std::collections::HashSet;
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, TRUE};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, IsWindowVisible,
    };

    unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        if unsafe { IsWindowVisible(hwnd) }.as_bool() && unsafe { GetWindowTextLengthW(hwnd) } > 0 {
            list.push(hwnd);
        }
        TRUE
    }

    let mut hwnds: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut hwnds as *mut _ as isize));
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<ForegroundInfo> = Vec::new();
    for h in hwnds {
        // 列表里要显示窗口标题（同名进程靠它区分），这里有超时兜底
        let Some(info) = app_of_window(h, true) else { continue };
        // 本软件自己不给标记（标了也没意义），同名进程只留一条
        if is_self(&info.path) || !seen.insert(lower(&info.path)) {
            continue;
        }
        out.push(info);
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

#[cfg(not(windows))]
fn visible_processes() -> Vec<ForegroundInfo> {
    Vec::new()
}

#[cfg(not(windows))]
fn foreground_app() -> Option<ForegroundInfo> {
    None
}
