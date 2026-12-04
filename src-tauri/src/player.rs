//! 播放源：Windows SMTC（系统媒体传输控件）。
//!
//! 走系统而不挂钩网易云客户端的原因：SMTC 是播放器向系统注册的统一出口，
//! 网易云、QQ音乐、Spotify、浏览器网页播放全都会出现在这里，
//! 客户端怎么更新都不影响我们读到的曲名 / 歌手 / 进度。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

const TICK_MS: u64 = 250;

/// FILETIME 纪元（1601-01-01）到 Unix 纪元的秒数
const EPOCH_DIFF_SECS: f64 = 11_644_473_600.0;

/// 最近一次快照。事件只在变化时推，后开的窗口（设置页）拿不到，
/// 所以这里留一份，让窗口挂载时能主动问一次。
static LATEST: Mutex<Option<NowPlaying>> = Mutex::new(None);

/// SMTC 管理器，**必须复用**。
///
/// 这是个踩过的坑，别改回"每拍重建"：`RequestAsync()` 是 WinRT 的跨进程异步激活，
/// 每次调用都要经 SHCORE 走一遍套间激活、投递到 Windows 线程池。实测**每次调用都会
/// 留下若干线程池线程且永不回收** —— 早先每 250ms 调一次，跑半小时能攒出上千个线程，
/// 主进程吃掉 5 个核，表现是整机卡顿、鼠标一动就掉帧、任务栏右键菜单要 10 秒。
/// 现在只取一次，之后每拍只读它的会话列表（`GetCurrentSession` / `GetSessions` 都是同步调用）。
#[cfg(windows)]
static MGR: Mutex<Option<windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager>> =
    Mutex::new(None);

/// 管理器创建次数。复用生效时整个进程只有 1，日志里能直接看出来。
static MGR_BUILDS: AtomicU32 = AtomicU32::new(0);

/// 创建失败后的退避截止时间（unix 毫秒）。系统媒体服务短暂无响应时，
/// 每拍重试等于把泄漏原路搬回来，所以失败后隔一会儿再试。
static MGR_RETRY_AT: AtomicU64 = AtomicU64::new(0);

/// 用户指定的播放器（SMTC 的 AUMID）。None = 自动挑选。
///
/// 前端把设置里的选择推过来，播放线程每拍都读它 —— 换了播放器不用重启线程。
static PREF: Mutex<Option<String>> = Mutex::new(None);
/// 锁定了指定播放器：它不在时不再退回自动挑选（读不到就当作没有播放）。
static PIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 「指定的播放器不在」只记一次日志，别每 250ms 刷一行
static PREF_MISS_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 封面缓存：(曲名 \u{1} 歌手, data URL)。
///
/// 抓封面要开一次流、读几万字节，放进每 250ms 的 tick 里太重，
/// 所以只在换歌时抓一次，前端换歌后再问 `now_cover` 取。
/// 拿不到时存空串，同一首不反复重试。
static COVER: Mutex<Option<(String, String)>> = Mutex::new(None);

fn cover_key(title: &str, artist: &str) -> String {
    format!("{}\u{1}{}", title, artist)
}

/// 标准 Base64。只为封面这一处用，不值得引入依赖。
fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// 把 SMTC 的 AUMID 变成人看得懂的名字。
///
/// 桌面播放器上报的是 exe 名（`CloudMusic.exe`），UWP 上报的是
/// `Publisher.App_arch!App` 这种包标识。两种都取"最像名字的那一段"。
fn app_name(aumid: &str) -> String {
    if aumid.is_empty() {
        return "未知播放器".into();
    }
    let tail = aumid.rsplit('!').next().unwrap_or(aumid);
    let name = if aumid.to_ascii_lowercase().ends_with(".exe") {
        tail
    } else {
        tail.rsplit('.').next().unwrap_or(tail)
    };
    let name = name.trim_end_matches(".exe").trim();
    if name.is_empty() {
        return aumid.to_string();
    }
    // AUMID 里带的是包名片段，有些认不出是哪个软件。
    // 最典型的是系统自带的「媒体播放器」：解析出来是 ZuneMusic（它还叫 Zune 时代的名字），
    // 用户看到这个词完全对不上自己打开的那个窗口。
    pretty_app(name)
}

/// 把包名片段换成用户认得的名字。没收录的原样返回。
fn pretty_app(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        // Windows 11 自带的「媒体播放器」（Microsoft.ZuneMusic）
        "zunemusic" => "媒体播放器".into(),
        // 老版「Groove 音乐」，同一个包
        "zunemusicpreview" => "媒体播放器".into(),
        _ => name.to_string(),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct NowPlaying {
    /// 播放器显示名（来源应用），例如 `CloudMusic` / `Spotify`
    pub app: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: f64,
    pub position: f64,
    pub playing: bool,
    /// 这条 timeline 是否是"刚更新过的"。false 表示播放器几秒没刷新过，
    /// 前端据此判断"读到的进度比实际更旧"，不能拿它把歌词往回拽。
    pub fresh: bool,
    /// 这一拍检测到进度被拖动（前端或播放器里拖的都算）。
    /// true 时前端直接回锚，不再走"连 3 拍超前才回锚"的平滑逻辑。
    pub seeked: bool,
}

/// 暂停位置的状态机。
///
/// 播放器在暂停那一刻不一定刷新 timeline：`Position` 还是「上次更新那一刻」的值，
/// 比我们播放时外推到的时间点早好几秒。直接把它报出去，前端就会看到进度突然倒退，
/// 把时钟往回拽 —— 表现就是"暂停后歌词先滑到下一句，随后又弹回来"。
/// 所以暂停后第一次读到，先按外推值把位置钉住，之后一直报这个冻结值；
/// 只有 timeline 真的变了（用户在暂停状态下拖进度条）才跟着更新。
#[derive(Default)]
struct PauseState {
    /// 上一拍读到的原始 timeline 位置
    last_raw: f64,
    /// 上一拍读数的时刻（判断 raw 的跳变是不是 seek 用）
    last_at: Option<std::time::Instant>,
    /// 暂停期间对外报的位置（冻结值）
    frozen: Option<f64>,
    /// 上一拍是否在播
    was_playing: bool,
}

#[cfg(windows)]
fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 取 SMTC 管理器。**整个进程生命周期内只会真正创建一次**（见 `MGR` 的注释）。
#[cfg(windows)]
fn manager() -> Option<windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as Manager;

    // 已缓存：直接克隆一个接口指针（就是一次 AddRef，不碰系统）
    if let Ok(g) = MGR.lock() {
        if let Some(m) = g.as_ref() {
            return Some(m.clone());
        }
    }
    if now_ms() < MGR_RETRY_AT.load(Ordering::Relaxed) {
        return None;
    }

    let mgr = match Manager::RequestAsync() {
        Ok(op) => match op.get() {
            Ok(m) => m,
            Err(_) => {
                MGR_RETRY_AT.store(now_ms() + 30_000, Ordering::Relaxed);
                crate::logbuf::warn("SMTC 管理器读取失败，30 秒后重试");
                return None;
            }
        },
        Err(_) => {
            MGR_RETRY_AT.store(now_ms() + 30_000, Ordering::Relaxed);
            crate::logbuf::warn("SMTC 管理器请求失败，30 秒后重试");
            return None;
        }
    };

    let n = MGR_BUILDS.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 {
        crate::logbuf::info("SMTC 管理器已就绪（之后全程复用，不再每次请求）");
    } else {
        // 正常不该出现第二次；真出现了说明管理器失效重建过，留个痕迹
        crate::logbuf::warn(&format!("SMTC 管理器重建（第 {n} 次）"));
    }
    if let Ok(mut g) = MGR.lock() {
        *g = Some(mgr.clone());
    }
    Some(mgr)
}

/// 本进程当前线程数。用来盯"线程泄漏"这类看不见的劣化 —— 正常是个位数几十。
#[cfg(windows)]
fn thread_count() -> Option<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).ok()?;
        let me = std::process::id();
        let mut e = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut n: u32 = 0;
        let mut ok = Thread32First(snap, &mut e).is_ok();
        while ok {
            if e.th32OwnerProcessID == me {
                n += 1;
            }
            ok = Thread32Next(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        Some(n)
    }
}

pub fn spawn(app: AppHandle) {
    thread::spawn(move || {
        #[cfg(windows)]
        unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }

        let mut last_key = String::new();
        let mut last_app = String::new();
        let mut last_playing = true;
        let mut was_alive = false;
        let mut pause = PauseState::default();
        let mut ticks: u64 = 0;

        loop {
            // 整拍的耗时：单次采样里任何一个 WinRT 调用卡住都会体现在这里
            let t_tick = std::time::Instant::now();
            let snap = read_snapshot(&mut pause);
            let tick_ms = t_tick.elapsed().as_millis();
            if tick_ms > 400 {
                crate::logbuf::info(&format!("采样耗时 {tick_ms}ms（正常 < 20ms）"));
            }
            match snap {
                Some(np) => {
                    was_alive = true;
                    store(Some(&np));
                    let key = format!("{}\u{1}{}", np.title, np.artist);
                    if np.app != last_app {
                        last_app = np.app.clone();
                        crate::logbuf::info(&format!("当前播放器：{}", np.app));
                    }
                    if key != last_key {
                        last_key = key.clone();
                        crate::logbuf::info(&format!(
                            "换曲：{} - {}（{}s，source=SMTC）",
                            np.title, np.artist, np.duration.round() as i64
                        ));
                        let _ = app.emit("track-changed", &np);
                    }
                    if np.playing != last_playing {
                        last_playing = np.playing;
                        crate::logbuf::info(if np.playing {
                            "播放状态：播放中"
                        } else {
                            "播放状态：已暂停"
                        });
                    }
                    let _ = app.emit("player-tick", &np);
                }
                None => {
                    if was_alive {
                        was_alive = false;
                        last_key.clear();
                        store(None);
                        crate::logbuf::info("播放已停止（读不到会话）");
                        let _ = app.emit("player-stopped", ());
                    }
                }
            }
            // 每 60 秒记一次线程数。线程泄漏是"用久了才卡"的典型成因，平时看不出来，
            // 留个基线在日志里，下次再出现同类问题能第一时间定位。
            ticks += 1;
            if ticks % (60_000 / TICK_MS) == 0 {
                #[cfg(windows)]
                if let Some(n) = thread_count() {
                    if n > 150 {
                        crate::logbuf::warn(&format!("主进程线程数偏高：{n}（正常应低于 60）"));
                    } else {
                        crate::logbuf::info(&format!("主进程线程数 {n}"));
                    }
                }
            }

            thread::sleep(Duration::from_millis(TICK_MS));
        }
    });
}

fn store(np: Option<&NowPlaying>) {
    if let Ok(mut g) = LATEST.lock() {
        *g = np.cloned();
    }
}

/// 当前播放快照。新开的窗口（设置页）挂载时问一次，避免只听到 tick 却没有曲目信息。
#[tauri::command]
pub fn now_playing() -> Option<NowPlaying> {
    LATEST.lock().ok().and_then(|g| g.clone())
}

/// 当前曲目的身份串（`歌名\u{1}歌手`），没有在播就是空串。
///
/// 候选清单要靠它判断"这份结果还是不是当前这首" —— 交给前端自己比容易被
/// 各窗口的 tick 时序坑到（设置窗慢半拍就永远显示"正在换…"）。
pub(crate) fn current_track() -> String {
    LATEST
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|np| format!("{}\u{1}{}", np.title, np.artist)))
        .unwrap_or_default()
}

/// 当前曲目的封面（data URL）。取不到返回 None。
#[tauri::command]
pub fn now_cover() -> Option<String> {
    let np = LATEST.lock().ok().and_then(|g| g.clone())?;
    let key = cover_key(&np.title, &np.artist);
    let g = COVER.lock().ok()?;
    match g.as_ref() {
        Some((k, v)) if *k == key && !v.is_empty() => Some(v.clone()),
        _ => None,
    }
}

/// 从 SMTC 的缩略图流里读一张封面，编成 data URL。
#[cfg(windows)]
fn grab_cover(
    props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties,
) -> Option<String> {
    use windows::core::Interface;
    use windows::Storage::Streams::{DataReader, IInputStream, IRandomAccessStreamWithContentType};

    let thumb = props.Thumbnail().ok()?;
    let op: windows::Foundation::IAsyncOperation<IRandomAccessStreamWithContentType> =
        thumb.OpenReadAsync().ok()?;
    let stream = op.get().ok()?;
    let size = stream.Size().ok()? as usize;
    // 正常封面 20~200 KB；超过 3 MB 的一律不要，免得 base64 卡住 IPC
    if size == 0 || size > 3_000_000 {
        return None;
    }

    let input = stream.cast::<IInputStream>().ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    reader.LoadAsync(size as u32).ok()?.get().ok()?;
    let mut buf = vec![0u8; size];
    reader.ReadBytes(&mut buf).ok()?;

    let mime = if buf.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if buf.starts_with(b"GIF8") {
        "image/gif"
    } else if buf.starts_with(b"BM") {
        "image/bmp"
    } else if buf.len() > 12 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    };
    Some(format!("data:{};base64,{}", mime, b64(&buf)))
}

#[cfg(windows)]
fn now_unix() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(windows)]
fn aumid_of(
    s: &windows::Media::Control::GlobalSystemMediaTransportControlsSession,
) -> String {
    s.SourceAppUserModelId()
        .map(|h| h.to_string())
        .unwrap_or_default()
}

/// 设置页「歌词」标签用：当前系统里所有能读到播放信息的播放器。
#[derive(Serialize)]
pub struct PlayerInfo {
    /// 用来记住选择（AUMID，进程重启也不会变）
    pub id: String,
    pub name: String,
    pub playing: bool,
}

// ---------------------------------------------------------------- 媒体控制

/// 在命令线程上调用 SMTC 前先把 COM 初始化一次。
/// 播放线程初始化过，但 Tauri 的命令跑在别的线程，不初始化就拿不到接口。
#[cfg(windows)]
fn with_session<F>(f: F) -> bool
where
    F: FnOnce(&windows::Media::Control::GlobalSystemMediaTransportControlsSession) -> bool,
{
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let Some(mgr) = manager() else {
        crate::logbuf::info("媒体命令：没有 SMTC 管理器");
        return false;
    };
    // 命令必须发到"词板正在读的那个会话"上，选会话逻辑与 read_snapshot 共用。
    // 用 GetCurrentSession 会在指定了播放来源、或有别的会话抢走 current 时打错对象。
    let t0 = std::time::Instant::now();
    let Some(session) = pick_session(&mgr) else {
        crate::logbuf::info("媒体命令：没选中会话");
        return false;
    };
    let pick_ms = t0.elapsed().as_millis();
    if pick_ms >= 150 {
        crate::logbuf::info(&format!("会话选择耗时 {pick_ms}ms（GetSessions 在慢播放器上会拖）"));
    }
    f(&session)
}

/// 四个媒体命令都必须走 `spawn_blocking`。
///
/// 它们是同步的 `#[tauri::command]` 时跑在**主线程**上，而 `op.get()` 是阻塞等待
/// WinRT 异步操作完成 —— 播放器慢一点（有的要一两秒）整个窗口就跟着冻住：
/// 不重绘、不响应点击，只有播放器那边真的切了。用户看到的就是
/// "点了暂停，词板卡住不动，但歌确实暂停了"。
async fn run_ctl<F>(name: &'static str, f: F) -> bool
where
    F: FnOnce() -> bool + Send + 'static,
{
    let t0 = std::time::Instant::now();
    let ok = tauri::async_runtime::spawn_blocking(f).await.unwrap_or(false);
    // 播放器回话慢的时候要能一眼看出来是它慢，别再去猜主线程被卡住了
    // 媒体命令是低频操作（用户手点），每次都记：出问题时能直接看出是"命令没发出去"
    // 还是"播放器回话慢"，不用再靠猜。
    let ms = t0.elapsed().as_millis();
    crate::logbuf::info(&format!("媒体命令 {name} 返回 {ok}，耗时 {ms}ms"));
    ok
}

/// 播放 / 暂停：按**目标状态**发命令，不走 `TryTogglePlayPauseAsync`。
///
/// toggle 是让播放器按它**自己缓存的**播放状态去取反。网易云的缓存会和实际状态
/// 脱节（缓存说在放、其实停着）：这时点我们的「播放」，它算出来"该暂停"，
/// 于是发了个暂停 —— 返回 true，但一点动静都没有。用户看到的就是
/// 「按了播放没反应、图标来回闪」，重启网易云才好。
///
/// `TryPlayAsync` / `TryPauseAsync` 是幂等的：已经在放时再发一次 play 什么都不做，
/// 不会像 toggle 那样把状态越切越乱。
#[tauri::command]
pub async fn media_set(playing: bool) -> bool {
    run_ctl(if playing { "play" } else { "pause" }, move || {
        #[cfg(windows)]
        {
            with_session(|s| {
                let op = if playing {
                    s.TryPlayAsync()
                } else {
                    s.TryPauseAsync()
                };
                op.and_then(|o| o.get()).unwrap_or(false)
            })
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
    .await
}

#[tauri::command]
pub async fn media_next() -> bool {
    run_ctl("next", || {
        #[cfg(windows)]
        {
            with_session(|s| s.TrySkipNextAsync().and_then(|op| op.get()).unwrap_or(false))
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
    .await
}

#[tauri::command]
pub async fn media_prev() -> bool {
    run_ctl("prev", || {
        #[cfg(windows)]
        {
            with_session(|s| s.TrySkipPreviousAsync().and_then(|op| op.get()).unwrap_or(false))
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
    .await
}

/// 跳转到指定进度（秒）。SMTC 要的是 100ns 单位的 tick。
#[tauri::command]
pub async fn media_seek(position: f64) -> bool {
    run_ctl("seek", move || {
        #[cfg(windows)]
        {
            let ticks = (position.max(0.0) * 10_000_000.0).round() as i64;
            with_session(|s| {
                s.TryChangePlaybackPositionAsync(ticks)
                    .and_then(|op| op.get())
                    .unwrap_or(false)
            })
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
    .await
}

#[tauri::command]
pub fn list_players() -> Vec<PlayerInfo> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut out: Vec<PlayerInfo> = Vec::new();
        // 走缓存的管理器。设置页停在「歌词」标签时这里是每 2 秒调一次，
        // 自己再 `RequestAsync()` 就等于把泄漏按 0.5 次/秒的速度搬回来。
        if let Some(mgr) = manager() {
            if let Ok(list) = mgr.GetSessions() {
                for i in 0..list.Size().unwrap_or(0) {
                    if let Ok(s) = list.GetAt(i) {
                        let id = aumid_of(&s);
                        if id.is_empty() || out.iter().any(|p| p.id == id) {
                            continue;
                        }
                        out.push(PlayerInfo {
                            name: app_name(&id),
                            playing: is_playing(&s),
                            id,
                        });
                    }
                }
            }
        }
        CoUninitialize();
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// 锁定已选择的播放器：true = 它不在时也不退回自动。
#[tauri::command]
pub fn set_player_pin(pin: bool) {
    PIN.store(pin, std::sync::atomic::Ordering::Relaxed);
    crate::logbuf::info(&format!("播放器锁定 → {}", if pin { "开" } else { "关" }));
}

/// 空串 = 自动。前端在启动和设置变化时推一次。
#[tauri::command]
pub fn set_player_pref(id: String) {
    let next = if id.trim().is_empty() { None } else { Some(id) };
    if let Ok(mut g) = PREF.lock() {
        *g = next.clone();
    }
    crate::logbuf::info(&format!(
        "播放来源 → {}",
        next.clone().unwrap_or_else(|| "自动".into())
    ));
}

#[cfg(windows)]
fn is_playing(
    s: &windows::Media::Control::GlobalSystemMediaTransportControlsSession,
) -> bool {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status;
    s.GetPlaybackInfo()
        .and_then(|i| i.PlaybackStatus())
        .map(|st| st == Status::Playing)
        .unwrap_or(false)
}

/// 选一个"当前该听谁"的会话。
///
/// **读进度和发命令必须共用这一份逻辑。** 以前读取走"指定的播放来源 → 当前会话 →
/// 第一个在播的"，而 seek / 上一曲 / 暂停这些命令一律拿 `GetCurrentSession()`，
/// 于是设了播放来源、或者有网页/语音抢走 current session 时，拖的是 A、唱的是 B ——
/// 用户看到的就是"拖了进度条，歌词不动"。
#[cfg(windows)]
fn pick_session(
    mgr: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager,
) -> Option<windows::Media::Control::GlobalSystemMediaTransportControlsSession> {
    let pref = PREF.lock().ok().and_then(|g| g.clone());

    // 用户在设置里指定了播放器：优先用那一个（哪怕它现在暂停着，也不该被别的会话抢走）。
    // 选中的播放器关掉了就退回自动，免得词板一直空着。
    let mut session = None;
    if let Some(want) = pref.as_ref() {
        if let Ok(list) = mgr.GetSessions() {
            for i in 0..list.Size().unwrap_or(0) {
                if let Ok(s) = list.GetAt(i) {
                    if aumid_of(&s) == *want {
                        session = Some(s);
                        break;
                    }
                }
            }
        }
        if session.is_none() {
            let pin = PIN.load(std::sync::atomic::Ordering::Relaxed);
            if !PREF_MISS_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                crate::logbuf::warn(&format!(
                    "指定的播放器不在运行：{want}（{}）",
                    if pin { "已锁定，等它回来" } else { "改用自动选择" }
                ));
            }
            // 锁定了就认死这个播放器：它退出后词板按"没有播放"处理，不偷偷换源
            if pin {
                return None;
            }
        } else {
            PREF_MISS_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }

    // 当前会话不等于"正在播的那个"：随便开个网页、视频、语音都能抢走 current session，
    // 这时读到的就是暂停的会话。它没在播时，优先挑一个真正在播放的。
    if session.is_none() {
        session = mgr.GetCurrentSession().ok();
        let current_plays = session.as_ref().map(is_playing).unwrap_or(false);
        if !current_plays {
            if let Ok(list) = mgr.GetSessions() {
                for i in 0..list.Size().unwrap_or(0) {
                    if let Ok(s) = list.GetAt(i) {
                        if is_playing(&s) {
                            session = Some(s);
                            break;
                        }
                    }
                }
            }
        }
    }
    session
}

/// 日志版的同步诊断：把这一拍的时间线细节记下来。
///
/// 只在"值得看"的时候打：发生 seek、这一拍明显迟到（正常 250ms）、位置往回退了，
/// 或者距离上次已经超过 8 秒。正常播放大约 8 秒一行，一首歌几十行，
/// 用户导出日志不会太夸张，但足够还原"歌词时快时慢"到底是哪一环在变。
struct DiagState {
    at: std::time::Instant,
    pos: f64,
}

static DIAG: Mutex<Option<DiagState>> = Mutex::new(None);

fn diag_sync(raw: f64, pos: f64, age: f64, playing: bool, fresh: bool, seeked: bool) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TICK_NO: AtomicU64 = AtomicU64::new(0);

    let now = std::time::Instant::now();
    let Ok(mut g) = DIAG.lock() else { return };
    let (gap_ms, force) = match g.as_ref() {
        Some(s) => {
            let gap = now.duration_since(s.at).as_millis() as u64;
            // 迟到的一拍最值得看：前端会拿"距上次 raw 变化的时间"再外推一次，
            // 这一拍一慢，多算的就是整整一拍。
            (gap, seeked || gap > 600 || pos + 0.3 < s.pos)
        }
        None => (0, true),
    };
    // 同一拍的重复采样（词板/设置窗各读一次）别刷屏
    if gap_ms < 200 && !force {
        return;
    }
    if !force && gap_ms < 8000 {
        return;
    }
    *g = Some(DiagState { at: now, pos });

    let n = TICK_NO.fetch_add(1, Ordering::Relaxed) + 1;
    crate::logbuf::info(&format!(
        "同步#{n} pos={pos:.3}s raw={raw:.3}s age={age:.3}s gap={gap_ms}ms play={} fresh={} seek={}",
        playing as u8,
        fresh as u8,
        seeked as u8
    ));
}

#[cfg(windows)]
fn read_snapshot(st: &mut PauseState) -> Option<NowPlaying> {
    // 复用缓存的管理器。**绝对不要在这里 RequestAsync**，那会每秒 4 次泄漏线程池线程。
    let mgr = manager()?;
    let t_all = std::time::Instant::now();
    let session = pick_session(&mgr)?;
    let t_pick = t_all.elapsed().as_millis();
    let aumid = aumid_of(&session);
    let app = app_name(&aumid);
    let t0 = std::time::Instant::now();
    let playing = is_playing(&session);
    let t_play = t0.elapsed().as_millis();
    if t_pick > 200 || t_play > 200 {
        crate::logbuf::info(&format!("采样慢：选会话 {t_pick}ms / 播放状态 {t_play}ms"));
    }

    // 时间线属性是同步读取（`GetTimelineProperties` 不起异步操作），可以每拍读。
    let t_tl = std::time::Instant::now();
    let tl = session.GetTimelineProperties().ok();
    let t_tl = t_tl.elapsed().as_millis();
    if t_tl > 200 {
        crate::logbuf::info(&format!("采样慢：时间线 {t_tl}ms"));
    }
    let raw = tl
        .as_ref()
        .and_then(|t| t.Position().ok())
        .map(|v| v.Duration as f64 / 1e7)
        .unwrap_or(0.0);
    let end = tl
        .as_ref()
        .and_then(|t| t.EndTime().ok())
        .map(|v| v.Duration as f64 / 1e7)
        .unwrap_or(0.0);

    // ---- 媒体属性：每拍读 ----
    //
    // 曾经为了"省开销"把这里改成"只在时长变了/进度回退了才读"，结果切歌当场翻车：
    // 换歌那一瞬 SMTC 的 timeline 往往还没刷新（position 还是上一首的、时长也还是旧的），
    // 三个判据一个都不成立，只能等 10 秒兜底 —— 表现就是"切歌后歌词不换，
    // 要等新歌第一句出来才变"。
    //
    // 实测过这笔开销到底有多大：`TryGetMediaPropertiesAsync` 跑 600 次线程只涨 2 个
    // （0.0033 次/次，而且会饱和），真正的泄漏源是 `Manager::RequestAsync`
    // （0.03 次/次），那个已经改成只取一次了。所以这里**每拍读，别省**。
    let t_props = std::time::Instant::now();
    let props = session.TryGetMediaPropertiesAsync().ok()?.get().ok()?;
    let t_props = t_props.elapsed().as_millis();
    if t_props > 200 {
        crate::logbuf::info(&format!("采样慢：读媒体属性 {t_props}ms"));
    }
    let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
    let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
    let album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();

    if title.is_empty() {
        return None;
    }

    // 换歌就抓一次封面；取不到也缓存空串，同一首歌不反复开流
    let key = cover_key(&title, &artist);
    let need_cover = match COVER.lock() {
        Ok(g) => !matches!(g.as_ref(), Some((k, _)) if *k == key),
        Err(_) => false,
    };
    if need_cover {
        let data = grab_cover(&props).unwrap_or_default();
        if let Ok(mut g) = COVER.lock() {
            *g = Some((key, data));
        }
    }

    let (position, duration, fresh, seeked) = match tl {
        Some(t) => {
            // SMTC 给的 Position 是「上次更新时间那一刻」的位置，不是现在。
            // 播放器往往几秒才更新一次 timeline，直接用就会整体滞后 ——
            // 歌词慢半句就是这么来的。这里按 LastUpdatedTime 外推到现在。
            let elapsed = t
                .LastUpdatedTime()
                .ok()
                .map(|dt| now_unix() - (dt.UniversalTime as f64 / 1e7 - EPOCH_DIFF_SECS))
                .unwrap_or(0.0);

            // age = 这条 timeline 距现在多久没刷新过。
            // 播放器的刷新间隔普遍在 1~5 秒，所以外推不能只认 2 秒内的：
            // 只认 2 秒会让歌词恒定落后半句（读到的一直是几秒前的进度）。
            // 但也不能无限外推 —— 有些播放器干脆不维护 LastUpdatedTime，
            // 那 elapsed 会是个天文数字，直接加进去就把歌词推到片尾。
            const MAX_AGE: f64 = 15.0;
            const FRESH_SECS: f64 = 2.5;
            // ---- seek 检测 ----
            // 进度条被拖（不管是我们发的还是用户在播放器里拖的）时，Position 会跳一下，
            // 跳变量远超"这段时间正常播放该走的量"。这时**不能**再用 age 外推：
            // 播放器往往没同步刷新 LastUpdatedTime，按旧 age 加回去就把刚跳到的位置
            // 又推歪了；反过来 raw 没变、age 继续涨，则会沿着旧轨迹一直走，
            // 表现就是"拖完进度条歌词不跟着动"。
            let now_instant = std::time::Instant::now();
            let seeked = match st.last_at {
                Some(prev) => {
                    let dt = now_instant.duration_since(prev).as_secs_f64();
                    let jump = (raw - st.last_raw).abs();
                    jump > 1.5 && jump > dt * 1.5 + 1.0
                }
                None => false,
            };
            st.last_at = Some(now_instant);

            let age = if elapsed.is_finite() && elapsed > 0.0 { elapsed } else { 0.0 };
            let valid = age <= MAX_AGE;
            let extrapolate = if seeked {
                // 刚 seek：Position 就是"现在"的位置，别再补年龄
                0.0
            } else if valid {
                age
            } else {
                0.0
            };
            let fresh = seeked || age <= FRESH_SECS;
            let now_pos = (raw + extrapolate).max(0.0);

            // 暂停时 timeline 不再刷新，外推值会一直往上走，所以只能取一次。
            // 取的就是"这一刻"的外推值 —— 它才是按下暂停时真正的播放位置。
            let raw_changed = (raw - st.last_raw).abs() > 0.05;
            let pos = if playing {
                st.frozen = None;
                st.was_playing = true;
                st.last_raw = raw;
                now_pos
            } else {
                let take = st.was_playing || st.frozen.is_none() || raw_changed;
                if take {
                    st.frozen = Some(now_pos);
                    st.last_raw = raw;
                }
                st.was_playing = false;
                st.frozen.unwrap_or(now_pos)
            };
            let pos = if end > 0.0 { pos.min(end) } else { pos };
            if crate::about::LOG_BUILD {
                diag_sync(raw, pos, age, playing, fresh, seeked);
            }
            (pos, end, fresh, seeked)
        }
        None => (0.0, 0.0, false, false),
    };

    Some(NowPlaying {
        app,
        title,
        artist,
        album,
        duration,
        position,
        fresh,
        seeked,
        playing,
    })
}

#[cfg(not(windows))]
fn read_snapshot(_st: &mut PauseState) -> Option<NowPlaying> {
    None
}

#[cfg(test)]
mod tests {
    use super::app_name;

    #[test]
    fn reads_desktop_exe_names() {
        // 桌面播放器：AUMID 就是 exe 名
        assert_eq!(app_name("CloudMusic.exe"), "CloudMusic");
        assert_eq!(app_name("QQMusic.exe"), "QQMusic");
        assert_eq!(app_name("Spotify.exe"), "Spotify");
    }

    #[test]
    fn reads_uwp_package_names() {
        // UWP：Publisher.App_arch!App，取最后一段里最像名字的那一截
        assert_eq!(
            app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
            "Spotify"
        );
        assert_eq!(
            app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"),
            "媒体播放器"
        );
    }

    #[test]
    fn names_unknown_apps_as_is() {
        assert_eq!(app_name("SomeVendor.WeirdApp_x!WeirdApp"), "WeirdApp");
    }

    #[test]
    fn falls_back_on_unknown() {
        assert_eq!(app_name(""), "未知播放器");
    }
}
