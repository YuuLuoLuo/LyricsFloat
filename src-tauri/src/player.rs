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

/// 实验性「音频检测辅助验证」开关（设置页手动开启，默认关闭）。
/// 开启后只在进度过期滑行时读目标播放器的音频会话电平，用来更早判定缓冲/出声。
static AUDIO_PROBE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[tauri::command]
pub fn set_audio_probe(on: bool) {
    AUDIO_PROBE.store(on, Ordering::Relaxed);
    crate::logbuf::info(&format!(
        "音频检测辅助验证 → {}",
        if on { "开" } else { "关" }
    ));
}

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
    /// 采样时刻的**软件估算位置**（秒）。播放中不中断时不会突然倒退；
    /// 前端校准只认这个值。
    pub position: f64,
    /// 播放器 SMTC 上报的原始 Position（秒），仅诊断 / 设置页读数，不可当"现在"。
    pub raw_position: f64,
    /// timeline 距现在多久没刷新（秒）
    pub age: f64,
    pub playing: bool,
    /// 这条 timeline 是否是"刚更新过的"（age ≤ 2.5s）
    pub fresh: bool,
    /// 数据已过期（滑行 / 冻结），不可用于反向回锚
    pub stale: bool,
    /// position 是否含估算（kind != reported）
    pub estimated: bool,
    /// reported | extrapolated | coasting | frozen
    pub kind: String,
    /// 这一拍检测到可信的进度拖动（新鲜 timeline 上的大幅跳变，或暂停中位置变了）
    pub seeked: bool,
    /// 当前是否由「网易云增强（BetterNCM 数据桥）」接管
    #[serde(default)]
    pub ncm_active: bool,
}

/// 同步状态机。
///
/// 播放器在暂停/慢刷新时不一定会刷新 timeline：`Position` 和 `LastUpdatedTime`
/// 会停在旧值。直接把它当"现在"报出去，前端就会看到进度倒退再把时钟拽回去。
/// 这里把「播放器上报位置 raw」和「软件估算位置 position」分开：
/// - fresh（age ≤ 2.5s）：直接信任 raw + age；
/// - 慢刷新（fresh 成立过、age 平滑增长）：沿锚点 1× 滑行，不做 15 秒断崖；
/// - 从未新鲜 / age 跳变：以 raw 重锚或从锚点滑行，不拿离谱的 age 外推；
/// - 滑行太久（25 秒）且 raw 毫无变化：冻结在最后估算值，等新数据/raw 变化再恢复。
#[derive(Default)]
struct SyncState {
    last_raw: f64,
    last_age: f64,
    last_at: Option<std::time::Instant>,
    /// 滑行锚点
    anchor_pos: Option<f64>,
    anchor_at: Option<std::time::Instant>,
    last_pos: f64,
    /// 当前这份 raw 锚点是否曾经新鲜过
    fresh_seen: bool,
    /// 距上次 fresh 已经过了多久（秒）
    stale_for: f64,
    /// raw 上次真正变化的时刻
    raw_at: Option<std::time::Instant>,
    /// 滑行超限后冻结，直到 fresh 或 raw 变化才解除
    stale_frozen: bool,
    /// 暂停期间对外报的位置（冻结值）
    frozen: Option<f64>,
    was_playing: bool,
    /// 曲目身份（换歌重置状态）
    track: String,
    /// 上一次同步诊断的 kind（变化时强制记日志）
    last_diag_kind: Option<String>,
    /// 目标播放器连续静音了多久（秒，仅音频检测开启时有意义）
    audio_silent_for: f64,
}

const FRESH_SECS: f64 = 2.5;
const SEEK_JUMP: f64 = 1.5;
/// 滑行超过这么久且 raw 没变化 → 冻结（防缓冲/断网时歌词一直往前跑）。
/// 音频检测开启且检测到目标播放器在出声时不受此限；检不到/关闭时按这个兜底。
const COAST_FREEZE_SECS: f64 = 12.0;
/// 音频检测判定目标播放器连续静音这么久 → 立即冻结（缓冲/断网）
const AUDIO_SILENT_FREEZE: f64 = 1.5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Reported,
    Extrapolated,
    Coasting,
    Frozen,
}
impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Reported => "reported",
            Kind::Extrapolated => "extrapolated",
            Kind::Coasting => "coasting",
            Kind::Frozen => "frozen",
        }
    }
}

/// 一拍的估算结果
struct Est {
    pos: f64,
    raw: f64,
    age: f64,
    fresh: bool,
    stale: bool,
    estimated: bool,
    kind: Kind,
    seeked: bool,
    audio: Option<bool>,
}

/// 换曲时重置同步状态（曲目身份变了才重置）
fn switch_track(st: &mut SyncState, key: &str) {
    if st.track != key {
        *st = SyncState::default();
        st.track = key.to_string();
    }
}

/// 单拍估算（纯状态机，不依赖 WinRT，便于单测）。
fn estimate(
    st: &mut SyncState,
    raw: f64,
    age: f64,
    end: f64,
    playing: bool,
    now: std::time::Instant,
    audio: Option<bool>,
) -> Est {
    let dt = st
        .last_at
        .map(|t| now.duration_since(t).as_secs_f64().clamp(0.0, 5.0))
        .unwrap_or(0.0);
    let age = if age.is_finite() && age >= 0.0 { age } else { 0.0 };
    let has_prev = st.last_at.is_some();
    let raw_changed = has_prev && (raw - st.last_raw).abs() > 0.05;
    let jump = (raw - st.last_raw).abs();
    let since_raw = st
        .raw_at
        .map(|t| now.duration_since(t).as_secs_f64())
        .unwrap_or(0.0);
    let fresh_age = age <= FRESH_SECS;
    // 可信 seek：新鲜 timeline 上的大幅跳变，且跳变量远超经过时间能解释的范围
    let seeked = raw_changed && jump > SEEK_JUMP && jump > since_raw * 1.5 + 1.0 && fresh_age;
    if raw_changed {
        st.raw_at = Some(now);
    }
    let clamp = |p: f64| -> f64 {
        let p = p.max(0.0);
        if end > 0.0 {
            p.min(end)
        } else {
            p
        }
    };

    let pos;
    let kind;
    let fresh;
    let stale;

    if !playing {
        if st.was_playing || st.frozen.is_none() {
            // 暂停这一拍：冻结在切换瞬间的估算位置（不用 raw 直接覆盖）
            let p = if st.was_playing && fresh_age && raw_changed {
                raw + age
            } else if st.was_playing && st.last_pos > 0.0 {
                st.last_pos + dt
            } else {
                raw
            };
            st.frozen = Some(clamp(p));
        } else if raw_changed {
            // 暂停中 timeline 变了：用户在播放器里拖了进度条
            st.frozen = Some(clamp(raw));
        }
        pos = clamp(st.frozen.unwrap_or(raw));
        kind = Kind::Frozen;
        fresh = fresh_age;
        stale = !fresh_age;
        // 暂停期间锚点钉在冻结位置：恢复播放时不能把暂停时长算进滑行
        st.anchor_pos = Some(pos);
        st.anchor_at = Some(now);
        st.audio_silent_for = 0.0;
    } else if fresh_age {
        // 新鲜：直接信任 raw + age
        pos = clamp(if seeked { raw } else { raw + age });
        kind = if seeked || age <= 0.05 {
            Kind::Reported
        } else {
            Kind::Extrapolated
        };
        fresh = true;
        stale = false;
        st.fresh_seen = true;
        st.stale_for = 0.0;
        st.stale_frozen = false;
        st.audio_silent_for = 0.0;
        st.anchor_pos = Some(pos);
        st.anchor_at = Some(now);
    } else {
        // 过期数据：绝不输出倒退，宁可滑行或冻结
        let elapsed = st
            .anchor_at
            .map(|t| now.duration_since(t).as_secs_f64().max(0.0))
            .unwrap_or(0.0);
        let smooth = st.fresh_seen && (age - st.last_age - dt).abs() <= 1.0 && age >= st.last_age;
        let next_stale = st.stale_for + dt;
        if let Some(a) = audio {
            if a {
                st.audio_silent_for = 0.0;
            } else {
                st.audio_silent_for += dt;
            }
        }
        let audible = audio == Some(true);
        // 音频检测明确静音一段时间 → 立即冻结；检测不到/关闭时按滑行上限兜底
        let want_freeze = (audio == Some(false) && st.audio_silent_for >= AUDIO_SILENT_FREEZE)
            || (!audible && next_stale >= COAST_FREEZE_SECS);
        if st.stale_frozen && !raw_changed {
            if audible {
                // 冻住期间音频重新出声了：从冻结位置恢复滑行
                pos = clamp(st.last_pos + dt);
                kind = Kind::Coasting;
                st.stale_frozen = false;
                st.anchor_pos = Some(pos);
                st.anchor_at = Some(now);
            } else {
                pos = clamp(st.last_pos);
                kind = Kind::Frozen;
            }
            fresh = false;
            stale = true;
            st.stale_for = next_stale;
        } else if st.fresh_seen && smooth {
            if want_freeze {
                pos = clamp(st.last_pos);
                kind = Kind::Frozen;
                st.stale_frozen = true;
            } else {
                pos = clamp(st.anchor_pos.unwrap_or(raw) + elapsed);
                kind = Kind::Coasting;
                st.anchor_pos = Some(pos);
                st.anchor_at = Some(now);
            }
            fresh = false;
            stale = true;
            st.stale_for = next_stale;
        } else if raw_changed {
            // 从未新鲜或 age 跳变后 raw 有新值：重锚（不算 seek）
            pos = clamp(raw);
            kind = Kind::Reported;
            fresh = false;
            stale = true;
            st.fresh_seen = false;
            st.stale_for = 0.0;
            st.stale_frozen = false;
            st.anchor_pos = Some(pos);
            st.anchor_at = Some(now);
        } else {
            if st.anchor_pos.is_none() {
                st.anchor_pos = Some(clamp(raw));
                st.anchor_at = Some(now);
            }
            if want_freeze {
                pos = clamp(st.last_pos);
                kind = Kind::Frozen;
                st.stale_frozen = true;
            } else {
                pos = clamp(st.anchor_pos.unwrap_or(raw) + elapsed);
                kind = Kind::Coasting;
                st.anchor_pos = Some(pos);
                st.anchor_at = Some(now);
            }
            fresh = false;
            stale = true;
            st.stale_for = next_stale;
        }
    }

    let estimated = kind != Kind::Reported;
    st.last_raw = raw;
    st.last_age = age;
    st.last_at = Some(now);
    st.last_pos = pos;
    st.was_playing = playing;

    Est {
        pos,
        raw,
        age,
        fresh,
        stale,
        estimated,
        kind,
        seeked,
        audio,
    }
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
        let mut pause = SyncState::default();
        let mut ticks: u64 = 0;

        loop {
            // 整拍的耗时：单次采样里任何一个 WinRT 调用卡住都会体现在这里
            let t_tick = std::time::Instant::now();
            let mut snap = read_snapshot(&mut pause);
            // 网易云增强：满足接管条件时用插件数据覆盖（或单独合成）快照
            match snap.as_mut() {
                Some(np) => {
                    crate::ncm_enhance::apply_to_snapshot(np);
                }
                None => {
                    snap = crate::ncm_enhance::synth_snapshot(pref_allows_ncm());
                }
            }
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
    let active = crate::ncm_enhance::active();
    if active {
        if let Some(d) = crate::ncm_enhance::cover_data_url() {
            return Some(d);
        }
    }
    let np = LATEST.lock().ok().and_then(|g| g.clone())?;
    let key = cover_key(&np.title, &np.artist);
    let g = COVER.lock().ok()?;
    match g.as_ref() {
        Some((k, v)) if *k == key && !v.is_empty() => Some(v.clone()),
        // 网易云增强接管时插件没给封面（或下载失败）：回落到 SMTC 抓到的封面
        Some((_, v)) if active && !v.is_empty() => Some(v.clone()),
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

/// 当前播放器显示名（没有在播就是空串）。网易云增强判定"当前播放来源"时用。
pub(crate) fn current_app() -> String {
    LATEST
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|np| np.app.clone()))
        .unwrap_or_default()
}

/// 播放来源设置是否允许网易云接管：未锁定指定播放器时允许；锁定了则必须锁的是网易云。
pub(crate) fn pref_allows_ncm() -> bool {
    if !PIN.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    PREF.lock()
        .ok()
        .and_then(|g| g.clone())
        .map(|p| {
            let l = p.to_lowercase();
            l.contains("cloudmusic") || p.contains("网易云")
        })
        .unwrap_or(false)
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
    if crate::ncm_enhance::active() {
        let kind = if playing { "play" } else { "pause" };
        let ok = tauri::async_runtime::spawn_blocking(move || {
            crate::ncm_enhance::send_command(kind, None)
        })
        .await
        .unwrap_or(false);
        crate::logbuf::info(&format!("媒体命令 {kind}（网易云增强）返回 {ok}"));
        if ok {
            return true;
        }
        crate::logbuf::info("网易云增强控制未成功，回落 SMTC 控制");
    }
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
    if crate::ncm_enhance::active() {
        let ok = tauri::async_runtime::spawn_blocking(|| {
            crate::ncm_enhance::send_command("next", None)
        })
        .await
        .unwrap_or(false);
        crate::logbuf::info(&format!("媒体命令 next（网易云增强）返回 {ok}"));
        if ok {
            return true;
        }
        crate::logbuf::info("网易云增强控制未成功，回落 SMTC 控制");
    }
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
    if crate::ncm_enhance::active() {
        let ok = tauri::async_runtime::spawn_blocking(|| {
            crate::ncm_enhance::send_command("prev", None)
        })
        .await
        .unwrap_or(false);
        crate::logbuf::info(&format!("媒体命令 prev（网易云增强）返回 {ok}"));
        if ok {
            return true;
        }
        crate::logbuf::info("网易云增强控制未成功，回落 SMTC 控制");
    }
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
    if crate::ncm_enhance::active() {
        let ms = position.max(0.0) * 1000.0;
        let ok = tauri::async_runtime::spawn_blocking(move || {
            crate::ncm_enhance::send_command("seek", Some(ms))
        })
        .await
        .unwrap_or(false);
        crate::logbuf::info(&format!("媒体命令 seek（网易云增强）返回 {ok}"));
        if ok {
            return true;
        }
        crate::logbuf::info("网易云增强控制未成功，回落 SMTC 控制");
    }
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

fn diag_sync(e: &Est, playing: bool, last_kind: &mut Option<String>) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TICK_NO: AtomicU64 = AtomicU64::new(0);

    let now = std::time::Instant::now();
    let Ok(mut g) = DIAG.lock() else { return };
    let kind_s = e.kind.as_str().to_string();
    let kind_changed = last_kind.as_deref() != Some(kind_s.as_str());
    let (gap_ms, force) = match g.as_ref() {
        Some(s) => {
            let gap = now.duration_since(s.at).as_millis() as u64;
            (
                gap,
                e.seeked || e.stale || kind_changed || gap > 600 || e.pos + 0.3 < s.pos,
            )
        }
        None => (0, true),
    };
    if gap_ms < 200 && !force {
        return;
    }
    if !force && gap_ms < 8000 {
        return;
    }
    *g = Some(DiagState { at: now, pos: e.pos });
    *last_kind = Some(kind_s.clone());

    let n = TICK_NO.fetch_add(1, Ordering::Relaxed) + 1;
    let audio_s = match e.audio {
        Some(true) => "1",
        Some(false) => "0",
        None => "-",
    };
    crate::logbuf::info(&format!(
        "同步#{n} pos={:.3}s raw={:.3}s age={:.3}s kind={} stale={} est={} audio={} gap={gap_ms}ms play={} fresh={} seek={}",
        e.pos,
        e.raw,
        e.age,
        kind_s,
        e.stale as u8,
        e.estimated as u8,
        audio_s,
        playing as u8,
        e.fresh as u8,
        e.seeked as u8
    ));
}

/// 从 SMTC 的 AUMID 取可执行文件名（桌面播放器形如 `CloudMusic.exe`）。
/// UWP 包标识拿不到进程名，直接放弃检测（返回 None，按无音频检测兜底）。
fn target_exe_of(aumid: &str) -> Option<String> {
    let n = aumid.trim();
    if !n.to_ascii_lowercase().ends_with(".exe") {
        return None;
    }
    let base = n.rsplit(['\\', '/']).next().unwrap_or(n);
    Some(base.to_ascii_lowercase())
}

/// 目标播放器进程及其子进程（有些播放器音频放在渲染/子进程里）。
#[cfg(windows)]
fn process_tree(target_exe: &str) -> Option<std::collections::HashSet<u32>> {
    use std::collections::HashSet;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut list: Vec<(u32, u32, String)> = Vec::new();
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..len]).to_ascii_lowercase();
            list.push((e.th32ProcessID, e.th32ParentProcessID, name));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        let mut set: HashSet<u32> = HashSet::new();
        for (pid, _, name) in &list {
            if name == target_exe {
                set.insert(*pid);
            }
        }
        if set.is_empty() {
            return None;
        }
        loop {
            let mut added = false;
            for (pid, ppid, _) in &list {
                if set.contains(ppid) && !set.contains(pid) {
                    set.insert(*pid);
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
        Some(set)
    }
}

/// 方案 A：读目标播放器的音频会话电平。
///
/// 返回 `Some(true)` 正在出声、`Some(false)` 会话存在但静音/无电平，
/// `None` 探测失败或无法判断（播放器静音、独占模式、找不到会话、UWP 等），
/// 调用方按原有滑行上限兜底。
#[cfg(windows)]
fn probe_audio(aumid: &str) -> Option<bool> {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2,
        IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

    let target = target_exe_of(aumid)?;
    let pids = process_tree(&target)?;
    unsafe {
        let enumr: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = enumr.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None).ok()?;
        let sessions = mgr.GetSessionEnumerator().ok()?;
        let count = sessions.GetCount().ok()?;
        let mut any_matched = false;
        let mut any_unmuted = false;
        for i in 0..count {
            let Ok(ctrl) = sessions.GetSession(i) else { continue };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
            let Ok(pid) = ctrl2.GetProcessId() else { continue };
            if !pids.contains(&pid) {
                continue;
            }
            any_matched = true;
            // 用户把这一路静音/拉到 0：电平也是 0，不能当卡顿证据
            let muted = ctrl
                .cast::<ISimpleAudioVolume>()
                .ok()
                .map(|v| {
                    let m = v.GetMute().map(|b| b.0 != 0).unwrap_or(false);
                    let vol = v.GetMasterVolume().unwrap_or(1.0);
                    m || vol <= 0.001
                })
                .unwrap_or(false);
            if muted {
                continue;
            }
            any_unmuted = true;
            if let Ok(state) = ctrl.GetState() {
                if state != AudioSessionStateActive {
                    continue;
                }
            }
            if let Ok(meter) = ctrl.cast::<IAudioMeterInformation>() {
                if let Ok(peak) = meter.GetPeakValue() {
                    if peak > 1e-4 {
                        return Some(true);
                    }
                }
            }
        }
        if !any_matched {
            return None;
        }
        if !any_unmuted {
            return None;
        }
        Some(false)
    }
}

#[cfg(not(windows))]
fn probe_audio(_aumid: &str) -> Option<bool> {
    None
}

#[cfg(windows)]
fn read_snapshot(st: &mut SyncState) -> Option<NowPlaying> {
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

    // 换歌重置同步状态：上一首的滑行/冻结不能带进新曲
    switch_track(st, &format!("{}\u{1}{}", title, artist));

    let mut out_pos = 0.0f64;
    let mut out_raw = 0.0f64;
    let mut out_age = 0.0f64;
    let mut out_fresh = false;
    let mut out_stale = false;
    let mut out_est = false;
    let mut out_kind = Kind::Reported;
    let mut out_seeked = false;
    let duration = end;

    if let Some(t) = tl {
        // SMTC 给的 Position 是「上次更新时间那一刻」的位置，按 LastUpdatedTime 算 age。
        // age 离谱（有些播放器不维护 LastUpdatedTime）时不拿它外推，交给状态机滑行/冻结。
        let elapsed = t
            .LastUpdatedTime()
            .ok()
            .map(|dt| now_unix() - (dt.UniversalTime as f64 / 1e7 - EPOCH_DIFF_SECS))
            .unwrap_or(0.0);
        let age = if elapsed.is_finite() && elapsed > 0.0 { elapsed } else { 0.0 };
        // 音频检测只在「开启 + 正在播 + 数据已过期」时才查，平时零开销
        let audio = if AUDIO_PROBE.load(Ordering::Relaxed) && playing && age > FRESH_SECS {
            probe_audio(&aumid)
        } else {
            None
        };
        let e = estimate(st, raw, age, end, playing, std::time::Instant::now(), audio);
        if crate::about::LOG_BUILD {
            diag_sync(&e, playing, &mut st.last_diag_kind);
        }
        out_pos = e.pos;
        out_raw = e.raw;
        out_age = e.age;
        out_fresh = e.fresh;
        out_stale = e.stale;
        out_est = e.estimated;
        out_kind = e.kind;
        out_seeked = e.seeked;
    }

    Some(NowPlaying {
        app,
        title,
        artist,
        album,
        duration,
        position: out_pos,
        raw_position: out_raw,
        age: out_age,
        playing,
        fresh: out_fresh,
        stale: out_stale,
        estimated: out_est,
        kind: out_kind.as_str().to_string(),
        seeked: out_seeked,
        ncm_active: false,
    })
}

#[cfg(not(windows))]
fn read_snapshot(_st: &mut SyncState) -> Option<NowPlaying> {
    None
}

#[cfg(test)]
mod tests {
    use super::{
        app_name, estimate, switch_track, Kind, SyncState, COAST_FREEZE_SECS, FRESH_SECS,
    };
    use std::time::{Duration, Instant};

    /// 按拍喂数据，返回 (pos, kind, fresh, stale, seeked)
    struct Rig {
        st: SyncState,
        t: Instant,
        audio: Option<bool>,
    }
    impl Rig {
        fn new() -> Self {
            Rig {
                st: SyncState::default(),
                t: Instant::now(),
                audio: None,
            }
        }
        fn step(&mut self, raw: f64, age: f64, playing: bool) -> (f64, Kind, bool, bool, bool) {
            self.t += Duration::from_millis(250);
            let e = estimate(&mut self.st, raw, age, 300.0, playing, self.t, self.audio);
            (e.pos, e.kind, e.fresh, e.stale, e.seeked)
        }
    }

    #[test]
    fn age_crosses_15_without_backjump() {
        let mut r = Rig::new();
        // 新鲜起步
        let (p, k, f, st, _) = r.step(0.021, 0.1, true);
        assert!((p - 0.121).abs() < 0.01 && f && !st && k == Kind::Extrapolated);
        let mut last = p;
        // timeline 不再刷新，age 每拍 +0.25 直到越过 15 秒。
        // 启用音频检测且目标播放器持续出声：只滑行、不冻结
        r.audio = Some(true);
        let mut age = 2.5;
        let mut saw_coast = false;
        for _ in 0..90 {
            age += 0.25;
            let (p, k, f, st, _) = r.step(0.021, age, true);
            assert!(p + 0.001 >= last, "age={age:.2} pos {p:.3} 倒退于 {last:.3}");
            assert!(!f && st);
            if k == Kind::Coasting {
                saw_coast = true;
            }
            last = p;
        }
        assert!(saw_coast && last > 15.0, "应滑行跨过 15 秒，last={last}");
    }

    #[test]
    fn stale_raw_from_start_coasts_then_freezes() {
        let mut r = Rig::new();
        let (p0, k0, f0, st0, _) = r.step(0.028, 74.0, true);
        assert!((p0 - 0.028).abs() < 0.01 && !f0 && st0);
        assert!(matches!(k0, Kind::Reported | Kind::Coasting));
        // 30 秒 raw 不变、age 一直很大
        let mut last = p0;
        let mut froze = false;
        for i in 1..=120 {
            let age = 74.0 + i as f64 * 0.25;
            let (p, k, _, _st, _) = r.step(0.028, age, true);
            assert!(p + 0.001 >= last);
            if k == Kind::Frozen {
                froze = true;
                assert!((p - last).abs() < 0.01, "冻结后不应再前进");
            }
            last = p;
        }
        assert!(froze, "超过 {:?} 秒应冻结", COAST_FREEZE_SECS);
        // 冻结后再过几拍仍然不动
        let (p, k, _, _, _) = r.step(0.028, 140.0, true);
        assert!(k == Kind::Frozen && (p - last).abs() < 0.01);
    }

    #[test]
    fn fresh_recovery_calibrates_without_backjump() {
        let mut r = Rig::new();
        r.step(0.021, 0.02, true);
        r.audio = Some(true);
        let last = (1..=100).fold(0.0, |_, i| {
            let age = 0.02 + i as f64 * 0.25;
            r.step(0.021, age, true).0
        });
        assert!(last > 20.0);
        r.audio = None;
        // 播放器终于刷新 timeline，真实位置已经追上滑行
        let raw = last + 0.5;
        let (p, _, f, st, _) = r.step(raw, 0.02, true);
        assert!(f && !st);
        assert!(p + 0.1 >= last, "恢复时不应倒退");
    }

    #[test]
    fn real_backward_seek_is_seeked() {
        let mut r = Rig::new();
        r.step(100.0, 0.01, true);
        let (p, _, f, _, seeked) = r.step(20.0, 0.01, true);
        assert!(seeked && f);
        assert!((p - 20.0).abs() < 0.05);
    }

    #[test]
    fn stale_wild_jump_is_not_seek() {
        let mut r = Rig::new();
        r.step(10.0, 0.01, true);
        // stale 期间的 raw 乱跳：不算 seek
        for i in 1..=10 {
            let (_, _, _, st, seeked) = r.step(10.0, 2.6 + i as f64 * 0.25, true);
            assert!(st && !seeked);
        }
        let (p, _, f, st, seeked) = r.step(3.0, 5.0, true);
        assert!(!seeked && !f && st);
        assert!((p - 3.0).abs() < 0.1);
    }

    #[test]
    fn pause_resume_keeps_continuity() {
        let mut r = Rig::new();
        r.step(20.0, 0.01, true);
        let mut last = 0.0;
        for i in 1..=40 {
            let (p, _, _, _, _) = r.step(20.0, 0.01 + i as f64 * 0.25, true);
            last = p;
        }
        assert!(last > 29.0);
        // 暂停：raw 仍停在 20（旧 timeline），对外冻结在估算位置
        let (p, k, _, _, _) = r.step(20.0, 10.2, false);
        assert!(k == Kind::Frozen);
        assert!(p + 0.01 >= last && (p - last).abs() < 0.6, "p={p} last={last}");
        // 停 30 秒（raw 不变）
        let mut frozen_pos = p;
        for i in 1..=120 {
            let (p2, k2, _, _, _) = r.step(20.0, 10.2 + i as f64 * 0.25, false);
            assert!(k2 == Kind::Frozen);
            assert!((p2 - frozen_pos).abs() < 0.01);
            frozen_pos = p2;
        }
        // 恢复播放：timeline 仍旧（raw 20、age 更大），位置不能把暂停时长算进去、也不能弹回 20
        let (p3, _, _, _, _) = r.step(20.0, 40.5, true);
        assert!((p3 - frozen_pos).abs() < 1.0, "p3={p3} frozen={frozen_pos}");
    }

    #[test]
    fn audio_silent_freezes_early() {
        let mut r = Rig::new();
        r.step(0.0, 0.1, true);
        r.step(0.0, 2.4, true);
        r.audio = Some(false);
        let mut froze_at = None;
        for i in 1..=12 {
            let age = 2.4 + i as f64 * 0.25;
            let (_, k, _, _, _) = r.step(0.0, age, true);
            if k == Kind::Frozen && froze_at.is_none() {
                froze_at = Some(i as f64 * 0.25);
            }
        }
        let t = froze_at.expect("音频静音应触发冻结");
        assert!(t <= 1.75, "过期后应在约 1.5 秒内冻结，实际 {t}s");
    }

    #[test]
    fn audio_active_holds_coasting_and_resumes() {
        let mut r = Rig::new();
        r.step(5.0, 0.1, true);
        r.step(5.0, 2.4, true);
        r.audio = Some(true);
        let mut last = f64::NEG_INFINITY;
        let mut base_age = 2.4;
        for i in 1..=160 {
            base_age += 0.25;
            let (p, k, _, st, _) = r.step(5.0, base_age, true);
            assert!(st);
            assert!(p + 0.001 >= last, "有声滑行不应倒退");
            if k == Kind::Frozen {
                panic!("有声时不应冻结（i={i}）");
            }
            last = p;
        }
        assert!(last > 40.0);
        // 转静音：约 1.5 秒后冻结
        r.audio = Some(false);
        let mut frozen = false;
        for _ in 1..=12 {
            base_age += 0.25;
            let (_, k, _, _, _) = r.step(5.0, base_age, true);
            if k == Kind::Frozen {
                frozen = true;
            }
        }
        assert!(frozen, "转静音后应冻结");
        // 再次出声：从冻结位置恢复滑行
        r.audio = Some(true);
        base_age += 0.25;
        let (_, k, _, _, _) = r.step(5.0, base_age, true);
        assert_eq!(k, Kind::Coasting);
    }

    #[test]
    fn track_change_resets_state() {
        let mut st = SyncState::default();
        st.last_raw = 100.0;
        st.last_at = Some(Instant::now());
        st.fresh_seen = true;
        st.stale_for = 30.0;
        st.track = "A\u{1}B".into();
        switch_track(&mut st, "C\u{1}D");
        assert_eq!(st.track, "C\u{1}D");
        assert!(!st.fresh_seen && st.stale_for == 0.0 && st.last_at.is_none() && st.last_raw == 0.0);
        // 同一首不重置
        st.last_raw = 5.0;
        switch_track(&mut st, "C\u{1}D");
        assert_eq!(st.last_raw, 5.0);
        // 防止未使用常量警告
        assert!(FRESH_SECS > 0.0);
    }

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
