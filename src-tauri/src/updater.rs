//! 软件内更新：下载新版 → 校验 → 重启替换。
//!
//! 替换由**新下载的那个 exe 自己**完成：主进程启动它并带上
//! `--apply-update <旧exe路径> <旧pid>`，它在抢单实例互斥之前接管：
//! 等旧进程退出 → 备份旧 exe → 复制自己覆盖旧 exe → 启动 → 退出。
//!
//! 为什么不用 .bat：中文路径 + 代码页 + 控制台闪窗 + 杀软对"批处理替换 exe"更敏感。
//! 新 exe 本来就是同目录下的另一个文件，它可以覆盖旧文件；旧进程退出后不会有占用。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::about::{ver_cmp, APP_VERSION, REPO};

/// Release 里那个固定名字的附件（README 的直链也在用它）
const ASSET: &str = "LyricsFloat.exe";
/// 下载慢到这样就直接放弃，别让用户干等
const MAX_WAIT: Duration = Duration::from_secs(180);
/// 太小的文件肯定不是我们的程序
const MIN_BYTES: u64 = 1024 * 1024;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 已经下载好、等用户点"立即重启"的那份 exe
static READY: Mutex<Option<String>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Serialize)]
pub struct Progress {
    pub received: u64,
    pub total: u64,
    pub percent: u32,
}

/// 下载目录：数据目录下的 `update/`，和 exe 所在目录无关 ——
/// 便携版放在 U 盘、只读目录时也能下载。
fn update_dir() -> Option<PathBuf> {
    let dir = crate::settings_io::data_dir()?.join("update");
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// 下载新版 exe，返回暂存文件路径。
#[tauri::command]
pub async fn update_download(app: AppHandle) -> Result<String, String> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("正在下载中".into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    let res = tauri::async_runtime::spawn_blocking(move || download_blocking(&app))
        .await
        .map_err(|e| e.to_string())?;
    BUSY.store(false, Ordering::SeqCst);
    match &res {
        Ok(p) => {
            if let Ok(mut g) = READY.lock() {
                *g = Some(p.clone());
            }
        }
        Err(e) => crate::logbuf::warn(&format!("更新下载失败：{e}")),
    }
    res
}

/// 取消下载。传输中的那一次会在下一个数据块处退出。
#[tauri::command]
pub fn update_cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// 已经下好的新版路径（设置页重开时用来恢复"立即重启"按钮）。
#[tauri::command]
pub fn update_ready() -> Option<String> {
    let ready = READY.lock().ok().and_then(|g| g.clone())?;
    // 上次下好但没装、文件又被删了：别把按钮留在那里骗人
    if Path::new(&ready).is_file() {
        Some(ready)
    } else {
        None
    }
}

/// 启动 updater 进程并退出本程序。
#[tauri::command]
pub fn update_apply(app: AppHandle) -> Result<(), String> {
    let staged = READY
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .ok_or_else(|| "还没有下载好更新".to_string())?;
    if !Path::new(&staged).is_file() {
        return Err("更新文件不见了，请重新下载".into());
    }
    let old = std::env::current_exe().map_err(|e| format!("定位自身失败：{e}"))?;
    spawn_updater(&staged, &old)?;
    crate::logbuf::info(&format!("准备更新：{staged} → {}", old.display()));
    app.exit(0);
    Ok(())
}

fn spawn_updater(staged: &str, old: &Path) -> Result<(), String> {
    let pid = std::process::id().to_string();
    Command::new(staged)
        .arg("--apply-update")
        .arg(old)
        .arg(&pid)
        .spawn()
        .map_err(|e| format!("启动更新程序失败：{e}"))?;
    Ok(())
}

// ---------------------------------------------------------------- 下载

fn download_blocking(app: &AppHandle) -> Result<String, String> {
    let dir = update_dir().ok_or_else(|| "没有可写的更新目录".to_string())?;
    let part = dir.join("LyricsFloat.exe.part");
    let url = format!("https://github.com/{REPO}/releases/latest/download/{ASSET}");

    // 直连，不接系统/环境代理（代理软件常把 GitHub 下载域名带歪，直连反而通）。
    // 读超时压到 20 秒：卡住的连接要能尽快报错，取消也不必等太久。
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .build();

    let resp = agent
        .get(&url)
        .set("User-Agent", "lyricsfloat-updater")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(404, _) => "Release 里没有找到 LyricsFloat.exe".to_string(),
            ureq::Error::Status(code, _) => format!("GitHub 返回 {code}"),
            other => format!("连不上 GitHub：{other}"),
        })?;

    let total = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if total > MAX_BYTES {
        return Err("文件比预期大得多，已放弃下载".into());
    }

    let mut reader = resp.into_reader();
    let mut file = fs::File::create(&part).map_err(|e| format!("写入失败：{e}"))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut got: u64 = 0;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let started = Instant::now();

    loop {
        if CANCEL.load(Ordering::SeqCst) {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err("已取消".into());
        }
        if started.elapsed() > MAX_WAIT {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err("下载超时，请稍后重试".into());
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(&part);
                return Err(format!("下载中断：{e}"));
            }
        };
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入失败：{e}"))?;
        got += n as u64;
        if got > MAX_BYTES {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err("文件比预期大得多，已放弃下载".into());
        }
        if last_emit.elapsed() >= Duration::from_millis(120) {
            last_emit = Instant::now();
            let _ = app.emit(
                "update-progress",
                Progress {
                    received: got,
                    total,
                    percent: if total > 0 {
                        ((got.min(total)) * 100 / total) as u32
                    } else {
                        0
                    },
                },
            );
        }
    }
    drop(file);

    if got < MIN_BYTES {
        let _ = fs::remove_file(&part);
        return Err(format!("下载不完整（只有 {got} 字节）"));
    }
    if !looks_like_exe(&part) {
        let _ = fs::remove_file(&part);
        return Err("下载的内容不是可执行文件".into());
    }

    // 真正跑一下它，问它自己是哪个版本：这既能确认文件没坏，
    // 也能挡住"Release 里放错了旧文件"这种事故。
    let ver = probe_version(&part).ok_or_else(|| "下载的程序打不开，请稍后重试".to_string())?;
    if ver_cmp(&ver, APP_VERSION) != std::cmp::Ordering::Greater {
        let _ = fs::remove_file(&part);
        return Err(format!("下载到的版本是 {ver}，不比当前新"));
    }

    let final_path = dir.join(format!("LyricsFloat-{ver}.exe"));
    fs::rename(&part, &final_path).map_err(|e| format!("保存失败：{e}"))?;
    // 顺手清掉上一次下的旧版本
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p != final_path
                && p.extension().map(|x| x.eq_ignore_ascii_case("exe")).unwrap_or(false)
            {
                let _ = fs::remove_file(p);
            }
        }
    }
    crate::logbuf::info(&format!(
        "更新下载完成：{ver}（{} 字节）",
        got
    ));
    Ok(final_path.to_string_lossy().to_string())
}

/// PE 文件头：MZ + e_lfanew 处是 `PE\0\0`。截断/HTML 错误页都能被这一步挡住。
fn looks_like_exe(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return false;
    }
    let off = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    off + 4 <= bytes.len() && &bytes[off..off + 4] == b"PE\0\0"
}

/// 让刚下好的 exe 自己报版本（`--probe-version <文件>`），失败返回 None。
fn probe_version(exe: &Path) -> Option<String> {
    let out = exe.with_extension("ver");
    let _ = fs::remove_file(&out);
    let ok = Command::new(exe)
        .arg("--probe-version")
        .arg(&out)
        .spawn()
        .ok()?
        .wait()
        .ok()?
        .success();
    if !ok {
        return None;
    }
    let text = fs::read_to_string(&out).ok()?;
    let _ = fs::remove_file(&out);
    let v = text.trim().to_string();
    (!v.is_empty()).then_some(v)
}

// ---------------------------------------------------------------- 替换

/// 入口拦截：`--probe-version <文件>` 写出版本号就退出。
pub fn handle_probe_args(args: &[String]) -> bool {
    let Some(pos) = args.iter().position(|a| a == "--probe-version") else {
        return false;
    };
    if let Some(target) = args.get(pos + 1) {
        let _ = fs::write(target, APP_VERSION);
    }
    true
}

/// 入口拦截：`--apply-update <旧exe> <旧pid>` 负责等旧进程退出并替换。
/// 返回 true 表示"这个进程到此为止，不要初始化 Tauri"。
pub fn handle_apply_args(args: &[String]) -> bool {
    let Some(pos) = args.iter().position(|a| a == "--apply-update") else {
        return false;
    };
    let (Some(old), Some(pid)) = (
        args.get(pos + 1).map(String::as_str),
        args.get(pos + 2).and_then(|s| s.parse::<u32>().ok()),
    ) else {
        return true;
    };
    let old_path = Path::new(old);

    // 等旧进程真的退出：它还活着的时候文件是锁住的，复制一定失败
    if !wait_exit(pid, Duration::from_secs(30)) {
        return true;
    }

    // 备份，替换失败还能捡回来
    let bak = old_path.with_extension("exe.old");
    let _ = fs::copy(old_path, &bak);

    let Ok(me) = std::env::current_exe() else {
        return true;
    };
    // 杀软偶尔会短暂占住目标文件，重试几次
    let mut done = false;
    for _ in 0..20 {
        if fs::copy(&me, old_path).is_ok() {
            done = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }

    if done {
        let _ = Command::new(old_path).spawn();
        // 把自己也清掉：留着会在 update 目录里堆一堆旧安装包
        let _ = fs::remove_file(&me);
    } else {
        // 替换失败：把备份还回去，至少保证用户还有个能跑的程序
        let _ = fs::copy(&bak, old_path);
        let _ = Command::new(old_path).spawn();
    }
    true
}

#[cfg(windows)]
fn wait_exit(pid: u32, limit: Duration) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let start = Instant::now();
    loop {
        let alive = unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(h) => {
                    let _ = CloseHandle(h);
                    true
                }
                Err(_) => false,
            }
        };
        if !alive {
            return true;
        }
        if start.elapsed() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(not(windows))]
fn wait_exit(_pid: u32, _limit: Duration) -> bool {
    true
}

/// 启动时清掉上次留下的备份和半截文件。
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let bak = exe.with_extension("exe.old");
            let _ = fs::remove_file(bak);
            if let Ok(entries) = fs::read_dir(dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.extension().map(|x| x == "ver").unwrap_or(false) {
                        let _ = fs::remove_file(p);
                    }
                }
            }
        }
    }
    if let Some(dir) = update_dir() {
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                // 装完之后更新目录里的 exe 就没用了（装的时候那个进程删不掉自己，
                // 只能等下一次启动来清）
                let stale = p
                    .extension()
                    .map(|x| x == "part" || x.eq_ignore_ascii_case("exe"))
                    .unwrap_or(false);
                if stale {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }
}
