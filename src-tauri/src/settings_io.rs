//! 设置的落盘与导入导出。
//!
//! 存储位置：**应用自己的数据目录** `%APPDATA%\com.yuluo.lyricsfloat\settings.json`。
//!
//! 早先只存 WebView2 的 localStorage，换机器就丢；后来改成 exe 同目录的 json，
//! 结果绿色版旁边多一个文件、拷来拷去容易漏。现在收回到"程序内部"：
//! 目录由应用自己管，exe 目录保持干干净净只有一个 exe。
//! 需要备份/迁移时用导出导入（导出到桌面、把 json 拖回设置窗口）。
//!
//! 改名（歌词板 -> LyricsFloat）时 identifier 跟着变了，数据目录也跟着变，
//! 所以下面还留着老目录 `com.yuluo.lyricboard` 一条迁移路径。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FILE_NAME: &str = "settings.json";
/// 改名前的数据目录（identifier），首次启动把里面的 settings.json 搬过来
const LEGACY_APP_DIR: &str = "com.yuluo.lyricboard";
/// 上一版放在 exe 同目录的文件名，首次启动时搬进来
const LEGACY_NAME: &str = "lyric-board.settings.json";
/// 导出文件里带个版本号，将来字段改名时还能认出来
const SCHEMA: &str = "lyricsfloat.settings/1";

fn appdata_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("com.yuluo.lyricsfloat"))
}

/// 老位置（改名前的应用数据目录）
fn legacy_appdata_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(LEGACY_APP_DIR))
}

fn exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(Path::to_path_buf)
}

/// 目录能不能写（万一 APPDATA 被策略锁死，得退回 exe 目录）
fn writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-probe");
    if fs::write(&probe, b"1").is_err() {
        return false;
    }
    let _ = fs::remove_file(&probe);
    true
}

static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

/// 设置的存放位置。缓存起来：每次保存都去建目录、写探测文件太浪费。
fn settings_path() -> Option<PathBuf> {
    PATH.get_or_init(|| {
        if let Some(dir) = appdata_dir() {
            if writable(&dir) {
                return Some(dir.join(FILE_NAME));
            }
        }
        if let Some(dir) = exe_dir() {
            if writable(&dir) {
                return Some(dir.join(FILE_NAME));
            }
        }
        None
    })
    .clone()
}

fn legacy_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    // 改名前的应用数据目录：最可能是"升级上来"的那份
    if let Some(d) = legacy_appdata_dir() {
        out.push(d.join(FILE_NAME));
    }
    if let Some(d) = exe_dir() {
        out.push(d.join(LEGACY_NAME));
    }
    if let Some(d) = appdata_dir() {
        out.push(d.join(LEGACY_NAME));
    }
    out
}

/// 已存在的设置文件：新位置优先，其次上一版的位置（只读兜底）。
fn existing_path() -> Option<PathBuf> {
    if let Some(p) = settings_path() {
        if p.is_file() {
            return Some(p);
        }
    }
    legacy_candidates().into_iter().find(|p| p.is_file())
}

/// 把上一版留在 exe 旁边的设置搬进应用数据目录，搬完删掉旧文件 ——
/// 就是"exe 旁边多一个文件不方便整体挪走"这件事。
fn migrate_legacy() {
    let Some(dst) = settings_path() else { return };
    if dst.is_file() {
        return;
    }
    for old in legacy_candidates() {
        if old == dst {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&old) {
            if atomic_write(&dst, &text).is_ok() {
                let _ = fs::remove_file(&old);
            }
            return;
        }
    }
}

fn atomic_write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // 两个窗口可能同时保存，先写临时文件再 rename，读到的永远是完整的一份
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// 当前设置文件路径（给界面显示"设置存在哪"）
#[tauri::command]
pub fn settings_path_cmd() -> String {
    settings_path()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 读设置。文件不存在返回 None，前端据此决定"用默认值并立刻写一份"。
#[tauri::command]
pub fn settings_load() -> Option<String> {
    migrate_legacy();
    let path = existing_path()?;
    fs::read_to_string(path).ok()
}

/// 给别的模块（歌词缓存上限）只读地拿一份设置原文。
///
/// 不做迁移、不建目录：缓存那边只是想知道"上限多少"，读不到就用默认值。
pub(crate) fn read_settings() -> Option<String> {
    existing_path().and_then(|p| fs::read_to_string(p).ok())
}

/// 给 Rust 内部模块（托盘直接切换总开关）写回设置文本
pub(crate) fn write_settings_text(json: &str) -> bool {
    migrate_legacy();
    let Some(path) = settings_path() else { return false };
    atomic_write(&path, json).is_ok()
}

/// 写设置。返回实际写入的路径，失败返回空串。
#[tauri::command]
pub fn settings_save(json: String) -> String {
    migrate_legacy();
    let Some(path) = settings_path() else {
        return String::new();
    };
    match atomic_write(&path, &json) {
        Ok(()) => path.to_string_lossy().to_string(),
        Err(e) => {
            crate::logbuf::error(&format!("设置写入失败：{e}"));
            String::new()
        }
    }
}

/// 导出到桌面。返回写出的完整路径。
#[tauri::command]
pub fn settings_export(json: String) -> String {
    let Some(dir) = desktop_dir() else {
        return String::new();
    };
    let stamp = timestamp();
    let path = dir.join(format!("LyricsFloat设置-{stamp}.json"));
    let Some(text) = export_body(&json) else {
        return String::new();
    };
    match fs::write(&path, text) {
        Ok(()) => path.to_string_lossy().to_string(),
        Err(_) => String::new(),
    }
}

/// 导出文件的正文：包一层 schema 方便以后校验；导入时两种形态都认
fn export_body(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let body = serde_json::json!({ "schema": SCHEMA, "settings": v });
    Some(serde_json::to_string_pretty(&body).unwrap_or_else(|_| body.to_string()))
}

/// 导出设置：弹系统的「另存为」，让用户自己选位置。返回写出的路径，取消返回空串。
#[tauri::command]
pub fn settings_export_dialog(json: String) -> String {
    let Some(text) = export_body(&json) else {
        return String::new();
    };
    let Some(path) = pick_save_path("导出设置文件", &format!("LyricsFloat设置-{}.json", timestamp())) else {
        return String::new();
    };
    match fs::write(&path, text) {
        Ok(()) => path.to_string_lossy().to_string(),
        Err(e) => {
            crate::logbuf::error(&format!("导出设置失败：{e}"));
            String::new()
        }
    }
}

/// 导入设置：弹系统的「打开」，返回选中的文件路径（取消返回 None）
#[tauri::command]
pub fn settings_pick_import() -> Option<String> {
    pick_open_path("导入设置文件")
}

/// 实际在用的数据目录：优先 settings.json 的父目录。
/// APPDATA 被策略锁死时会退回 exe 目录，那时 report 的和 open 的必须是同一个地方，
/// 所以两个命令都走这里。
pub(crate) fn data_dir() -> Option<PathBuf> {
    settings_path()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(appdata_dir)
}

/// 软件数据目录（设置、歌词缓存、日志都在它下面）
#[tauri::command]
pub fn data_dir_cmd() -> String {
    data_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 在资源管理器里打开数据目录
#[tauri::command]
pub fn open_data_dir() -> bool {
    let Some(dir) = data_dir() else {
        return false;
    };
    let _ = fs::create_dir_all(&dir);
    open_in_explorer(&dir)
}

/// 读任意路径的备份文件（拖进设置窗口时用）。
#[tauri::command]
pub fn settings_import_file(path: String) -> Option<String> {
    let p = PathBuf::from(path);
    // 只认 json，且限个大小，别让人拖个 2GB 的电影进来
    let meta = fs::metadata(&p).ok()?;
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return None;
    }
    if p.extension().map(|e| e.eq_ignore_ascii_case("json")) != Some(true) {
        return None;
    }
    fs::read_to_string(p).ok()
}

#[cfg(target_os = "windows")]
fn desktop_dir() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Desktop, KF_FLAG_DEFAULT};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
        s
    }
}

#[cfg(not(target_os = "windows"))]
fn desktop_dir() -> Option<PathBuf> {
    None
}

// ---------------------------------------------------------------- 文件对话框

/// 系统的「另存为」。
///
/// 用 Win32 的 GetSaveFileNameW（comdlg32），不为一个对话框引 tauri-plugin-dialog ——
/// 那个插件还要配权限、加前端包，为一个按钮不值。
#[cfg(target_os = "windows")]
pub(crate) fn pick_save_path(dialog_title: &str, default_name: &str) -> Option<PathBuf> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetSaveFileNameW, OFN_HIDEREADONLY, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    // 双 \0 结尾：一个结束最后一项，一个结束整个过滤器表
    let filter: Vec<u16> = "设置文件 (*.json)\0*.json\0所有文件 (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = format!("{dialog_title}\0").encode_utf16().collect();

    let mut buf = vec![0u16; 1024];
    for (i, u) in default_name.encode_utf16().enumerate() {
        if i + 1 < buf.len() {
            buf[i] = u;
        }
    }

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    // 挂在前台窗口上，对话框才会压在设置页前面而不是藏在后面
    ofn.hwndOwner = unsafe { GetForegroundWindow() };
    ofn.lpstrFilter = PCWSTR(filter.as_ptr());
    ofn.lpstrFile = PWSTR(buf.as_mut_ptr());
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = PCWSTR(title.as_ptr());
    ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY;

    if !unsafe { GetSaveFileNameW(&mut ofn) }.as_bool() {
        return None; // 用户取消
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// 选一个文件夹（本地歌词源用）。
#[cfg(target_os = "windows")]
pub(crate) fn pick_folder(title: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
        BROWSEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let t: Vec<u16> = format!("{title}\0").encode_utf16().collect();
    let mut bi: BROWSEINFOW = unsafe { std::mem::zeroed() };
    bi.hwndOwner = unsafe { GetForegroundWindow() };
    bi.lpszTitle = PCWSTR(t.as_ptr());
    bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;

    let pidl = unsafe { SHBrowseForFolderW(&bi) };
    if pidl.is_null() {
        return None; // 用户取消
    }
    let mut buf = [0u16; 260];
    let ok = unsafe { SHGetPathFromIDListW(pidl, &mut buf) }.as_bool();
    unsafe { CoTaskMemFree(Some(pidl as *const core::ffi::c_void)) };
    if !ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    (!s.is_empty()).then_some(s)
}

#[cfg(not(target_os = "windows"))]
fn pick_folder(_title: &str) -> Option<String> {
    None
}

/// 选一个本地歌词文件夹。前端拿到路径后自己加进词源列表。
#[tauri::command]
pub fn pick_lyric_folder() -> Option<String> {
    pick_folder("选择本地歌词文件夹")
}

/// 选一个 exe（游戏模式里手动指定要标记的程序）。
#[cfg(target_os = "windows")]
fn pick_exe_dialog() -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let filter: Vec<u16> = "程序 (*.exe)\0*.exe\0所有文件 (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "选择要标记的程序\0".encode_utf16().collect();

    let mut buf = vec![0u16; 1024];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = unsafe { GetForegroundWindow() };
    ofn.lpstrFilter = PCWSTR(filter.as_ptr());
    ofn.lpstrFile = PWSTR(buf.as_mut_ptr());
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = PCWSTR(title.as_ptr());
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY;

    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    (!s.is_empty()).then_some(s)
}

#[cfg(not(target_os = "windows"))]
fn pick_exe_dialog() -> Option<String> {
    None
}

/// 选一个程序文件，前端把它加进游戏模式的标记列表。
#[tauri::command]
pub fn pick_exe_path() -> Option<String> {
    pick_exe_dialog()
}

#[cfg(target_os = "windows")]
pub(crate) fn pick_open_path(dialog_title: &str) -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let filter: Vec<u16> = "设置文件 (*.json)\0*.json\0所有文件 (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = format!("{dialog_title}\0").encode_utf16().collect();

    let mut buf = vec![0u16; 1024];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = unsafe { GetForegroundWindow() };
    ofn.lpstrFilter = PCWSTR(filter.as_ptr());
    ofn.lpstrFile = PWSTR(buf.as_mut_ptr());
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = PCWSTR(title.as_ptr());
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY;

    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    (!s.is_empty()).then_some(s)
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn pick_save_path(_dialog_title: &str, _default_name: &str) -> Option<PathBuf> {
    None
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn pick_open_path(_dialog_title: &str) -> Option<String> {
    None
}

#[cfg(target_os = "windows")]
pub(crate) fn open_in_explorer(dir: &Path) -> bool {
    use windows::core::{PCWSTR, HSTRING};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb = HSTRING::from("open");
    let target = HSTRING::from(dir.to_string_lossy().as_ref());
    // 返回值 > 32 才算成功（ShellExecuteW 的老约定）
    let ret = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    ret.0 as isize > 32
}

#[cfg(not(target_os = "windows"))]
fn open_in_explorer(_dir: &Path) -> bool {
    false
}

/// 本地时间戳 YYYYMMDD-HHMM，纯手算避免为一个文件名引入 chrono。
/// 日志导出也用它命名，所以是 pub(crate)。
pub(crate) fn timestamp() -> String {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        let t = unsafe { GetLocalTime() };
        format!(
            "{:04}{:02}{:02}-{:02}{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        String::from("backup")
    }
}
