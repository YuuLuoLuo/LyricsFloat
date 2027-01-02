//! 网易云增强模块（实验性）：BetterNCM 数据桥。
//!
//! 架构（与 `future.md` 一致，入口改到实验性设置）：
//! - 本机回环 WebSocket 服务（127.0.0.1 随机端口 + 随机 token，发现文件写在应用数据目录，
//!   同时写到已安装插件目录的 `bridge.json`）；
//! - BetterNCM 插件（独立仓库 `YuuLuoLuo/LyricsFloat-ncm-plugin`，安装时从它的最新 Release
//!   下载 `.plugin`，校验 SHA-256 后放进 BetterNCM 的 plugins 目录）
//!   推送曲目、播放状态、原生歌词，并执行播放控制；
//! - 接管判定纯函数 + 运行时覆盖：播放线程拿到插件快照时覆盖 NowPlaying；
//!   原生歌词走 `ncm_lyric_info` 给前端，失败时由前端只回落网易云在线源；
//! - 模块设置归前端设置文件保存，Rust 只存运行时状态；下次启动发现插件目录被删由前端清理。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::player::NowPlaying;

const PLUGIN_SLUG: &str = "lyricsfloat-enhance";
/// 插件独立仓库：插件源码与 .plugin 包都不再内嵌在本仓库，安装时从这里的最新 Release 下载
const PLUGIN_REPO: &str = "YuuLuoLuo/LyricsFloat-ncm-plugin";
const PLUGIN_RELEASES_URL: &str = "https://github.com/YuuLuoLuo/LyricsFloat-ncm-plugin/releases";
const PLUGIN_UA: &str = concat!(
    "LyricsFloat/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/YuuLuoLuo/LyricsFloat)"
);

/// 当前是否处于接管状态（播放线程每拍更新，媒体控制/歌词信息读它）
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// 服务端口
static PORT: AtomicU64 = AtomicU64::new(0);
/// 随机 token
static TOKEN: OnceLock<String> = OnceLock::new();

fn token() -> &'static str {
    TOKEN.get_or_init(make_token)
}

fn make_token() -> String {
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x1234_5678)
        ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut out = String::new();
    for _ in 0..4 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.push_str(&format!("{:016x}", seed.wrapping_mul(0x2545_F491_4F6C_DD1D)));
    }
    out
}

#[derive(Clone, Debug, Default)]
struct HelloInfo {
    plugin_version: String,
    ncm_version: String,
    enabled: bool,
}

#[derive(Clone, Debug)]
struct PlayInfo {
    playing: bool,
    pos_ms: f64,
    rate: f64,
    at: Instant,
}

impl PlayInfo {
    fn pos_now(&self) -> f64 {
        if self.playing {
            // 网易云窗口在后台时插件会被 Chromium 节流，状态可能几十秒才来一次；
            // 播放中就一直外推（封顶 5 分钟），有新消息会立刻校正，暂停时以插件状态为准。
            let dt = self.at.elapsed().as_secs_f64().min(300.0);
            self.pos_ms + dt * 1000.0 * self.rate.clamp(0.1, 4.0)
        } else {
            self.pos_ms
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NcmTrack {
    #[serde(rename = "songId", default)]
    pub song_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(rename = "coverUrl", default)]
    pub cover_url: String,
    #[serde(rename = "durationMs", default)]
    pub duration_ms: f64,
    #[serde(rename = "pureMusic", default)]
    pub pure_music: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginLyric {
    #[serde(rename = "songId", default)]
    pub song_id: String,
    #[serde(default)]
    pub lrc: String,
    #[serde(default)]
    pub tlyric: String,
    #[serde(default)]
    pub yrc: String,
    #[serde(default)]
    pub romalrc: String,
    #[serde(rename = "pureMusic", default)]
    pub pure_music: bool,
    #[serde(default)]
    pub status: String,
}

struct Ack {
    ok: bool,
    error: String,
}

struct Inner {
    enabled: bool,
    installed: bool,
    plugin_dir: String,
    plugin_path: String,
    hello: Option<HelloInfo>,
    connected: bool,
    last_seen: Option<Instant>,
    track: Option<NcmTrack>,
    state: Option<PlayInfo>,
    lyric: Option<PluginLyric>,
    /// 前端上报的歌词结果：(song_id, code)
    lyric_report: Option<(String, String)>,
    pending: HashMap<String, mpsc::Sender<Ack>>,
}

static INNER_CELL: OnceLock<Mutex<Inner>> = OnceLock::new();

fn inner() -> &'static Mutex<Inner> {
    INNER_CELL.get_or_init(|| {
        Mutex::new(Inner {
            enabled: false,
            installed: false,
            plugin_dir: String::new(),
            plugin_path: String::new(),
            hello: None,
            connected: false,
            last_seen: None,
            track: None,
            state: None,
            lyric: None,
            lyric_report: None,
            pending: HashMap::new(),
        })
    })
}

static WRITER: Mutex<Option<Arc<Mutex<TcpStream>>>> = Mutex::new(None);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn log_info(s: &str) {
    crate::logbuf::info(&format!("网易云增强：{s}"));
}
fn log_warn(s: &str) {
    crate::logbuf::warn(&format!("网易云增强：{s}"));
}

/* ============================================================ 小工具：base64 / SHA1 / WebSocket */

fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn ws_accept_key(key: &str) -> String {
    let mut s = key.trim().to_string();
    s.push_str("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    b64_encode(&sha1(s.as_bytes()))
}

fn encode_ws_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len < 126 {
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// 从缓冲区解析一帧（返回 opcode、payload、消耗字节数）。
#[cfg(test)]
fn parse_ws_frame(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let mut len = (buf[1] & 0x7f) as usize;
    let mut off = 2;
    if len == 126 {
        if buf.len() < 4 {
            return None;
        }
        len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        off = 4;
    } else if len == 127 {
        if buf.len() < 10 {
            return None;
        }
        let mut b = [0u8; 8];
        b.copy_from_slice(&buf[2..10]);
        len = u64::from_be_bytes(b) as usize;
        off = 10;
    }
    if masked {
        if buf.len() < off + 4 {
            return None;
        }
        let mask = [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]];
        off += 4;
        if buf.len() < off + len {
            return None;
        }
        let mut payload = buf[off..off + len].to_vec();
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
        return Some((opcode, payload, off + len));
    }
    if buf.len() < off + len {
        return None;
    }
    Some((opcode, buf[off..off + len].to_vec(), off + len))
}

fn read_ws_frame(stream: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr)?;
    let opcode = hdr[0] & 0x0f;
    let masked = hdr[1] & 0x80 != 0;
    let mut len = (hdr[1] & 0x7f) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        stream.read_exact(&mut b)?;
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        stream.read_exact(&mut b)?;
        len = u64::from_be_bytes(b);
    }
    if len > 4 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        stream.read_exact(&mut m)?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len as usize];
    if len > 0 {
        stream.read_exact(&mut payload)?;
    }
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Ok((opcode, payload))
}

fn write_frame(stream: &Arc<Mutex<TcpStream>>, opcode: u8, payload: &[u8]) -> bool {
    let Ok(mut s) = stream.lock() else { return false };
    let frame = encode_ws_frame(opcode, payload);
    s.write_all(&frame).is_ok()
}

fn send_json(v: &serde_json::Value) -> bool {
    let Ok(g) = WRITER.lock() else { return false };
    let Some(w) = g.as_ref() else { return false };
    write_frame(w, 0x1, v.to_string().as_bytes())
}

/* ============================================================ 发现文件 */

fn discovery_path() -> Option<PathBuf> {
    crate::settings_io::data_dir().map(|d| d.join("ncm-bridge.json"))
}

fn discovery_json() -> String {
    serde_json::json!({
        "port": PORT.load(Ordering::Relaxed),
        "token": token(),
        "pid": std::process::id(),
    })
    .to_string()
}

/// 插件是否还在：新版是 plugins 目录下的 `.plugin` 压缩包，
/// 旧版裸目录（plugins/lyricsfloat-enhance/manifest.json）也认，保证升级不掉状态
fn plugin_exists(plugin_path: &str) -> bool {
    let s = plugin_path.trim();
    if s.is_empty() {
        return false;
    }
    let p = Path::new(s);
    if p.is_file() {
        let ok_name = p
            .file_name()
            .map(|n| n.to_string_lossy().starts_with(PLUGIN_SLUG))
            .unwrap_or(false);
        let ok_ext = p
            .extension()
            .map(|e| e.eq_ignore_ascii_case("plugin"))
            .unwrap_or(false);
        return ok_name && ok_ext;
    }
    p.join("manifest.json").is_file()
}

fn write_discovery() {
    let text = discovery_json();
    if let Some(p) = discovery_path() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&p, &text);
    }
    // 已安装插件的目录里也放一份：插件用 plugin.pluginPath + '/bridge.json' 读，不依赖 APPDATA 路径
    let (plugin_path, plugin_dir) = inner()
        .lock()
        .map(|g| (g.plugin_path.clone(), g.plugin_dir.clone()))
        .unwrap_or_default();
    if !plugin_path.trim().is_empty() {
        let dir = PathBuf::from(plugin_path.trim());
        if dir.is_dir() {
            let _ = std::fs::write(dir.join("bridge.json"), &text);
        }
    }
    // BetterNCM 会把 .plugin 解包到 plugins_runtime/<slug>/ 里运行，
    // 插件读 plugin.pluginPath/bridge.json 实际指向这里
    if let Some(rt) = runtime_plugin_dir(&plugin_dir) {
        if rt.is_dir() {
            let _ = std::fs::write(rt.join("bridge.json"), &text);
        }
    }
    // 插件读不到自身目录时的兜底位置（BetterNCM 默认安装目录）
    let default_bn = PathBuf::from(r"C://betterncm");
    if default_bn.is_dir() {
        let _ = std::fs::write(default_bn.join("ncm-bridge.json"), &text);
    }
}

/// plugins 目录 → BetterNCM 解包后的插件运行目录（plugins_runtime/<slug>）
fn runtime_plugin_dir(plugin_dir: &str) -> Option<PathBuf> {
    let plugins = PathBuf::from(plugin_dir.trim());
    let base = plugins.parent()?;
    Some(base.join("plugins_runtime").join(PLUGIN_SLUG))
}

/* ============================================================ 连接与消息处理 */

pub fn spawn(app: AppHandle) {
    // 先占好端口再写发现文件
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            log_warn(&format!("本机桥监听失败：{e}"));
            return;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    PORT.store(port as u64, Ordering::Relaxed);
    let _ = token();
    write_discovery();
    log_info(&format!("本机桥已监听 127.0.0.1:{port}"));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(s) => {
                    let app2 = app.clone();
                    std::thread::spawn(move || handle_conn(app2, s));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    });
}

fn handle_conn(app: AppHandle, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    // 网易云最小化/被遮挡时渲染进程定时器会被节流，插件 ping 可能很久来一次；
    // 这里给足空闲时间，不要因为 8 秒没消息就把连接断掉（会反复重连丢曲目/封面）
    let _ = stream.set_read_timeout(Some(Duration::from_secs(300)));
    // 读 HTTP 握手
    let mut req = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
                if req.len() > 16 * 1024 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    let text = String::from_utf8_lossy(&req);
    let mut key = String::new();
    for line in text.lines() {
        let l = line.to_ascii_lowercase();
        if l.starts_with("sec-websocket-key:") {
            key = line[18..].trim().to_string();
        }
    }
    if key.is_empty() {
        return;
    }
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        ws_accept_key(&key)
    );
    if stream.write_all(resp.as_bytes()).is_err() {
        return;
    }
    let Ok(wstream) = stream.try_clone() else {
        return;
    };
    let writer = Arc::new(Mutex::new(wstream));
    {
        if let Ok(mut g) = WRITER.lock() {
            // 新连接顶掉旧连接（网易云重载插件时旧连接可能还没断）
            *g = Some(writer.clone());
        }
    }
    let mut authed = false;
    loop {
        match read_ws_frame(&mut stream) {
            Ok((0x8, _)) => break,
            Ok((0x9, p)) => {
                let _ = write_frame(&writer, 0xA, &p);
            }
            Ok((0x1, p)) => {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&p) {
                    if handle_message(&app, &mut authed, &v) {
                        let _ = app.emit("ncm-changed", ());
                    }
                }
            }
            Ok((0xA, _)) => {}
            Ok(_) => {}
            Err(_) => break,
        }
    }
    // 断开清理：只清自己的 writer；被新连接顶掉的旧连接退出时不能清掉新连接的状态
    let mut was_current = false;
    if let Ok(mut g) = WRITER.lock() {
        if let Some(w) = g.as_ref() {
            if Arc::ptr_eq(w, &writer) {
                *g = None;
                was_current = true;
            }
        }
    }
    if was_current {
        if let Ok(mut g) = inner().lock() {
            let was = g.connected;
            g.connected = false;
            g.hello = None;
            g.last_seen = None;
            // 保留 track/state/lyric：连接短暂抖动或网易云后台节流时不要每 8 秒就清一次
            g.pending.clear();
            if was {
                drop(g);
                log_info("插件连接已断开");
                let _ = app.emit("ncm-changed", ());
            }
        }
    }
}

fn handle_message(app: &AppHandle, authed: &mut bool, v: &serde_json::Value) -> bool {
    let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
    if ty == "ping" {
        if let Ok(mut g) = inner().lock() {
            if g.connected {
                g.last_seen = Some(Instant::now());
            }
        }
        return false;
    }
    if ty == "hello" {
        let tok = v.get("token").and_then(|x| x.as_str()).unwrap_or("");
        if tok != token() {
            log_warn("插件令牌校验失败，已断开");
            return false;
        }
        let enabled = v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
        let hello = HelloInfo {
            plugin_version: v
                .get("pluginVersion")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            ncm_version: v
                .get("ncmVersion")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            enabled,
        };
        if let Ok(mut g) = inner().lock() {
            g.connected = true;
            g.last_seen = Some(Instant::now());
            g.hello = Some(hello.clone());
        }
        *authed = true;
        log_info(&format!(
            "插件已连接（v{}，数据桥{}）",
            if hello.plugin_version.is_empty() {
                "?"
            } else {
                &hello.plugin_version
            },
            if enabled { "开" } else { "关" }
        ));
        let _ = app.emit("ncm-changed", ());
        return true;
    }
    if !*authed {
        return false;
    }
    match ty {
        "track" => {
            if let Ok(track) = serde_json::from_value::<NcmTrack>(v.clone()) {
                let mut changed_log = None;
                if let Ok(mut g) = inner().lock() {
                    g.last_seen = Some(Instant::now());
                    let changed = g
                        .track
                        .as_ref()
                        .map(|t| t.song_id != track.song_id)
                        .unwrap_or(true);
                    if changed {
                        changed_log = Some(format!(
                            "收到曲目：{} - {}（{}，{}ms，封面{}）",
                            track.title,
                            track.artist,
                            track.song_id,
                            track.duration_ms,
                            if track.cover_url.trim().is_empty() {
                                "无"
                            } else {
                                "有"
                            }
                        ));
                    }
                    g.track = Some(track);
                    if changed {
                        g.lyric = None;
                        g.lyric_report = None;
                    }
                }
                if let Some(s) = changed_log {
                    log_info(&s);
                }
                return true;
            }
        }
        "state" => {
            let playing = v.get("playing").and_then(|x| x.as_bool()).unwrap_or(false);
            let pos = v
                .get("positionMs")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0);
            let rate = v.get("rate").and_then(|x| x.as_f64()).unwrap_or(1.0);
            let mut state_log = None;
            if let Ok(mut g) = inner().lock() {
                g.last_seen = Some(Instant::now());
                if state_log_needed(&g, playing) {
                    state_log = Some(format!(
                        "收到播放状态：{} pos={:.1}s",
                        if playing { "播放中" } else { "暂停/未播放" },
                        pos / 1000.0
                    ));
                }
                g.state = Some(PlayInfo {
                    playing,
                    pos_ms: pos.max(0.0),
                    rate: if rate.is_finite() && rate > 0.0 { rate } else { 1.0 },
                    at: Instant::now(),
                });
            }
            if let Some(s) = state_log {
                log_info(&s);
            }
        }
        "lyric" => {
            if let Ok(ly) = serde_json::from_value::<PluginLyric>(v.clone()) {
                if let Ok(mut g) = inner().lock() {
                    g.last_seen = Some(Instant::now());
                    g.lyric = Some(ly);
                }
                return true;
            }
        }
        "ack" => {
            let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
            let error = v
                .get("error")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if let Ok(mut g) = inner().lock() {
                g.last_seen = Some(Instant::now());
                if let Some(tx) = g.pending.remove(&id) {
                    let _ = tx.send(Ack { ok, error });
                    return false;
                }
            }
        }
        _ => {}
    }
    false
}

/* ============================================================ 状态 / 接管判定 */

fn source_is_ncm_app(app: &str) -> bool {
    let l = app.to_lowercase();
    l.contains("cloudmusic") || app.contains("网易云")
}

/// 是否已连接：以 WebSocket 连接本身为准（读线程退出时才把 connected 置 false）。
///
/// 以前按「6 秒内收到过消息」判断，但网易云窗口在后台/最小化时 Chromium 会把页面
/// 定时器节流（最长约 1 分钟一次），插件没法按时发 ping/state，于是被误判成未连接：
/// 状态显示未连接、接管失效，还会回落到在线词源搜索。真正断线时连接线程会退出并清掉状态。
fn connected_recently(g: &Inner) -> bool {
    g.connected
}

fn plugin_enabled(g: &Inner) -> bool {
    g.hello.as_ref().map(|h| h.enabled).unwrap_or(false)
}

/// 纯函数：接管判定（便于单测）。
/// installed/file_exists/enabled/connected/plugin_on + 当前播放来源是否为网易云 + 是否有曲目
fn can_takeover(
    enabled: bool,
    file_exists: bool,
    connected: bool,
    plugin_on: bool,
    source_is_ncm: bool,
    has_track: bool,
) -> bool {
    enabled && file_exists && connected && plugin_on && source_is_ncm && has_track
}

fn plugin_playing(g: &Inner) -> bool {
    g.state.as_ref().map(|s| s.playing).unwrap_or(false)
}

/// 播放状态日志：首次、状态切换或每 5 秒最多一条
fn state_log_needed(g: &Inner, playing: bool) -> bool {
    use std::sync::atomic::AtomicU64;
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = LAST.load(Ordering::Relaxed);
    if last == 0 {
        LAST.store((now << 1) | playing as u64, Ordering::Relaxed);
        return true;
    }
    let last_playing = (last & 1) != 0;
    let last_ms = last >> 1;
    let _ = g;
    if last_playing != playing || now.saturating_sub(last_ms) > 5000 {
        LAST.store((now << 1) | playing as u64, Ordering::Relaxed);
        true
    } else {
        false
    }
}

/// 未接管原因日志：原因变化或每 5 秒最多一条
fn log_takeover_block(reason: &str) {
    use std::sync::atomic::AtomicU64;
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static LAST_REASON: OnceLock<Mutex<String>> = OnceLock::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let cell = LAST_REASON.get_or_init(|| Mutex::new(String::new()));
    let mut last = match cell.lock() {
        Ok(l) => l,
        Err(_) => return,
    };
    if *last != reason || now.saturating_sub(LAST_MS.load(Ordering::Relaxed)) > 5000 {
        *last = reason.to_string();
        LAST_MS.store(now, Ordering::Relaxed);
        log_info(&format!("未接管：{reason}"));
    }
}

fn apply_to_snapshot_inner(np: &mut NowPlaying, g: &mut Inner) -> bool {
    let source_is_ncm = source_is_ncm_app(&np.app);
    if !source_is_ncm {
        ACTIVE.store(false, Ordering::Relaxed);
        return false;
    }
    let file_exists = plugin_exists(&g.plugin_path);
    let ok = can_takeover(
        g.enabled,
        file_exists,
        connected_recently(g),
        plugin_enabled(g),
        source_is_ncm,
        g.track.is_some(),
    );
    if !ok {
        log_takeover_block(&format!(
            "enabled={} file={} connected={} plugin_on={} source_ncm={} has_track={} app={}",
            g.enabled,
            file_exists,
            connected_recently(g),
            plugin_enabled(g),
            source_is_ncm,
            g.track.is_some(),
            np.app
        ));
        ACTIVE.store(false, Ordering::Relaxed);
        return false;
    }
    let (track, state) = match (g.track.clone(), g.state.as_ref()) {
        (Some(t), Some(s)) => (t, s),
        _ => {
            log_takeover_block("缺少曲目或播放状态");
            ACTIVE.store(false, Ordering::Relaxed);
            return false;
        }
    };
    let pos = state.pos_now() / 1000.0;
    np.app = "网易云音乐".into();
    np.title = track.title;
    np.artist = track.artist;
    np.album = track.album;
    np.duration = (track.duration_ms / 1000.0).max(0.0);
    np.position = pos;
    np.raw_position = pos;
    np.age = 0.0;
    np.playing = state.playing;
    np.fresh = true;
    np.stale = false;
    np.estimated = false;
    np.kind = "reported".into();
    np.seeked = false;
    np.ncm_active = true;
    ACTIVE.store(true, Ordering::Relaxed);
    true
}

/// 播放线程：当前 SMTC 快照若是网易云且满足接管条件，用插件数据覆盖它。返回是否接管。
pub fn apply_to_snapshot(np: &mut NowPlaying) -> bool {
    let Ok(mut g) = inner().lock() else { return false };
    apply_to_snapshot_inner(np, &mut g)
}

/// 没有 SMTC 会话时（例如网易云未注册 SMTC，或暂停时会话消失），只要插件已连接、
/// 有曲目且播放来源允许网易云，就由插件数据单独造一份快照。
/// 暂停/未播放也合成：音乐软件还开着、有曲目时词板应停在暂停态（交给「暂停时隐藏」等
/// 自己的规则处理），只有关掉音乐软件 / 插件断开才算无播放。
pub fn synth_snapshot(pref_allows_ncm: bool) -> Option<NowPlaying> {
    let mut g = inner().lock().ok()?;
    let file_exists = plugin_exists(&g.plugin_path);
    let ok = can_takeover(
        g.enabled,
        file_exists,
        connected_recently(&g),
        plugin_enabled(&g),
        pref_allows_ncm,
        g.track.is_some(),
    );
    if !ok {
        return None;
    }
    let (track, state) = match (g.track.clone(), g.state.as_ref()) {
        (Some(t), Some(s)) => (t, s.clone()),
        _ => return None,
    };
    let pos = state.pos_now() / 1000.0;
    ACTIVE.store(true, Ordering::Relaxed);
    g.last_seen = Some(Instant::now());
    Some(NowPlaying {
        app: "网易云音乐".into(),
        title: track.title,
        artist: track.artist,
        album: track.album,
        duration: (track.duration_ms / 1000.0).max(0.0),
        position: pos,
        raw_position: pos,
        age: 0.0,
        playing: state.playing,
        fresh: true,
        stale: false,
        estimated: false,
        kind: "reported".into(),
        seeked: false,
        ncm_active: true,
    })
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

static COVER_CACHE: Mutex<Option<(String, String)>> = Mutex::new(None);

/// 插件安装当前阶段（空 / downloading / verifying / installing），设置页轮询显示实时状态
static INSTALL_STAGE: Mutex<String> = Mutex::new(String::new());

fn set_install_stage(stage: &str) {
    if let Ok(mut g) = INSTALL_STAGE.lock() {
        if g.as_str() != stage {
            *g = stage.to_string();
        }
    }
    if !stage.is_empty() {
        log_info(&format!("插件安装阶段：{}", install_stage_label(stage)));
    }
}

fn install_stage_label(stage: &str) -> &'static str {
    match stage {
        "downloading" => "下载中",
        "verifying" => "校验中",
        "installing" => "安装中",
        _ => "",
    }
}

fn install_stage_now() -> String {
    INSTALL_STAGE
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// 封面最大字节数：网易云原图可能有好几 MB（2400×2400 的 PNG 能到 5MB+），
/// 超过这个大小一律当作失败（回落 SMTC），绝不截断——截断的 JPEG 浏览器还能解码出上半张，
/// 显示出来就是"封面只有一半"。
const COVER_MAX_BYTES: usize = 8 * 1024 * 1024;

/// 网易云 CDN 支持 `?param=320y320` 返回缩略图。原图太大时直接下会被限速/截断，
/// 缩略图只要几十到一百多 KB，歌词软件用的最大也就几十像素，足够清晰。
fn cover_thumb_url(url: &str) -> String {
    if url.contains("param=") {
        return url.to_string();
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}param=320y320")
}

/// 下载封面并转成 data URL；失败返回 None（交给 SMTC 封面兜底）
fn download_cover_data(url: &str) -> Option<String> {
    let agent = crate::lyrics::build_agent(Duration::from_secs(5), Duration::from_secs(8));
    let resp = match agent
        .get(url)
        .set("User-Agent", crate::lyrics::UA)
        .set("Referer", "https://music.163.com/")
        .call()
    {
        Ok(r) => r,
        Err(e) => {
            log_warn(&format!("封面下载失败（{url}）：{e}"));
            return None;
        }
    };
    let mut bytes = Vec::new();
    if let Err(e) = resp
        .into_reader()
        .take((COVER_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
    {
        log_warn(&format!("封面读取失败（{url}）：{e}"));
        return None;
    }
    if bytes.is_empty() {
        log_warn(&format!("封面为空（{url}）"));
        return None;
    }
    if bytes.len() > COVER_MAX_BYTES {
        log_warn(&format!(
            "封面过大（{url}，超过 {} MB），放弃使用",
            COVER_MAX_BYTES / 1048576
        ));
        return None;
    }
    // 网易云 CDN 有时会返回错误页/半截图；不是图片或不完整就当作失败，交给 SMTC 兜底
    let is_jpeg = bytes.starts_with(&[0xFF, 0xD8]);
    let is_png = bytes.starts_with(&[0x89, b'P', b'N', b'G']);
    let is_gif = bytes.starts_with(b"GIF8");
    let is_bmp = bytes.starts_with(b"BM");
    let is_webp = bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    if !(is_jpeg || is_png || is_gif || is_bmp || is_webp) {
        log_warn(&format!("封面不是图片（{url}，{} 字节）", bytes.len()));
        return None;
    }
    // JPEG 必须有结束标记 FFD9：没有说明数据被截断了（只下了半张图）
    if is_jpeg && !bytes.ends_with(&[0xFF, 0xD9]) {
        log_warn(&format!(
            "封面数据不完整（{url}，{} 字节，缺少 JPEG 结束标记）",
            bytes.len()
        ));
        return None;
    }
    let mime = if is_png {
        "image/png"
    } else if is_gif {
        "image/gif"
    } else if is_bmp {
        "image/bmp"
    } else if is_webp {
        "image/webp"
    } else {
        "image/jpeg"
    };
    Some(format!("data:{mime};base64,{}", b64_encode(&bytes)))
}

/// 下载插件给的封面地址并转成 data URL（接管时给 `now_cover` 用）。
/// 优先请求 CDN 缩略图（`?param=320y320`），失败再退回原图地址。
pub fn cover_data_url() -> Option<String> {
    let url = current_cover_url()?;
    if let Ok(g) = COVER_CACHE.lock() {
        if let Some((u, data)) = g.as_ref() {
            if *u == url {
                return Some(data.clone());
            }
        }
    }
    let thumb = cover_thumb_url(&url);
    let data = match download_cover_data(&thumb) {
        Some(d) => Some(d),
        None if thumb != url => download_cover_data(&url),
        None => None,
    }?;
    if let Ok(mut g) = COVER_CACHE.lock() {
        *g = Some((url, data.clone()));
    }
    Some(data)
}

/// 插件曲目封面地址（接管时给封面缓存用）
pub fn current_cover_url() -> Option<String> {
    let g = inner().lock().ok()?;
    if !connected_recently(&g) || !plugin_enabled(&g) {
        return None;
    }
    let url = g.track.as_ref().map(|t| t.cover_url.clone()).unwrap_or_default();
    if url.trim().is_empty() {
        None
    } else {
        Some(url)
    }
}

/* ============================================================ 媒体控制 */

pub fn send_command(kind: &str, position_ms: Option<f64>) -> bool {
    if !active() {
        return false;
    }
    let id = format!("cmd-{}", now_ms());
    let (tx, rx) = mpsc::channel::<Ack>();
    {
        let Ok(mut g) = inner().lock() else { return false };
        if !connected_recently(&g) {
            return false;
        }
        g.pending.insert(id.clone(), tx);
    }
    let msg = serde_json::json!({
        "type": "cmd",
        "id": id,
        "kind": kind,
        "positionMs": position_ms,
    });
    if !send_json(&msg) {
        if let Ok(mut g) = inner().lock() {
            g.pending.remove(&id);
        }
        return false;
    }
    let res = rx.recv_timeout(Duration::from_millis(1800));
    if let Ok(mut g) = inner().lock() {
        g.pending.remove(&id);
    }
    match res {
        Ok(a) => {
            if !a.ok && !a.error.is_empty() {
                log_warn(&format!("控制 {kind} 失败：{}", a.error));
            }
            a.ok
        }
        Err(_) => {
            log_warn(&format!("控制 {kind} 超时（插件未回执）"));
            false
        }
    }
}

/* ============================================================ 歌词信息 / 状态 */

#[derive(Clone, Debug, Serialize)]
pub struct NcmLyricInfo {
    pub active: bool,
    pub song_id: String,
    /// inactive | loading | ready | pure | fail
    pub status: String,
    pub lrc: String,
    pub trans: String,
    pub yrc: String,
    pub pure_music: bool,
    pub title: String,
    pub artist: String,
}

fn lyric_info_inner(g: &Inner, active: bool) -> NcmLyricInfo {
    if !active {
        return NcmLyricInfo {
            active: false,
            song_id: String::new(),
            status: "inactive".into(),
            lrc: String::new(),
            trans: String::new(),
            yrc: String::new(),
            pure_music: false,
            title: String::new(),
            artist: String::new(),
        };
    }
    let track = g.track.clone().unwrap_or_default();
    let mut out = NcmLyricInfo {
        active: true,
        song_id: track.song_id.clone(),
        status: "loading".into(),
        lrc: String::new(),
        trans: String::new(),
        yrc: String::new(),
        pure_music: track.pure_music,
        title: track.title.clone(),
        artist: track.artist.clone(),
    };
    if track.pure_music {
        out.status = "pure".into();
        return out;
    }
    let Some(ly) = g.lyric.as_ref() else {
        return out;
    };
    if !ly.song_id.is_empty() && !track.song_id.is_empty() && ly.song_id != track.song_id {
        return out;
    }
    if ly.pure_music || ly.status == "pure" {
        out.status = "pure".into();
        out.pure_music = true;
        return out;
    }
    match ly.status.as_str() {
        "ready" => {
            if ly.lrc.trim().is_empty() && ly.yrc.trim().is_empty() {
                out.status = "fail".into();
            } else {
                out.status = "ready".into();
                out.lrc = ly.lrc.clone();
                out.trans = ly.tlyric.clone();
                out.yrc = ly.yrc.clone();
            }
        }
        "fail" => out.status = "fail".into(),
        _ => out.status = "loading".into(),
    }
    out
}

#[tauri::command]
pub fn ncm_lyric_info() -> NcmLyricInfo {
    inner()
        .lock()
        .map(|g| lyric_info_inner(&g, active()))
        .unwrap_or(NcmLyricInfo {
            active: false,
            song_id: String::new(),
            status: "inactive".into(),
            lrc: String::new(),
            trans: String::new(),
            yrc: String::new(),
            pure_music: false,
            title: String::new(),
            artist: String::new(),
        })
}

/// 前端把当前曲目的歌词结果回报给后端，设置页卡片据此显示状态。
#[tauri::command]
pub fn ncm_report_lyric(song_id: String, status: String) {
    if !matches!(
        status.as_str(),
        "native" | "fetching" | "pure" | "fallback_ok" | "fallback_fail"
    ) {
        return;
    }
    if let Ok(mut g) = inner().lock() {
        g.lyric_report = Some((song_id, status.clone()));
    }
    if status == "fallback_ok" || status == "fallback_fail" {
        log_info(&format!("歌词状态回报：{status}"));
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct NcmStatus {
    pub installed: bool,
    pub file_exists: bool,
    pub enabled: bool,
    pub connected: bool,
    pub data_bridge_on: bool,
    pub active: bool,
    pub playing: bool,
    pub plugin_version: String,
    pub plugin_installed_version: String,
    pub plugin_latest_version: String,
    pub plugin_update_available: bool,
    pub ncm_version: String,
    pub bn_version: String,
    pub plugin_dir: String,
    pub plugin_path: String,
    pub status: String,
    pub lyric_status: String,
    pub track_title: String,
    pub track_artist: String,
    /// 插件安装/更新当前阶段："" / downloading / verifying / installing
    pub install_stage: String,
}

fn lyric_status_label(g: &Inner, active: bool) -> String {
    if !active {
        return String::new();
    }
    let song_id = g.track.as_ref().map(|t| t.song_id.clone()).unwrap_or_default();
    if let Some((sid, code)) = g.lyric_report.as_ref() {
        if *sid == song_id {
            return match code.as_str() {
                "native" => "原生歌词",
                "fetching" => "正在获取原生歌词",
                "pure" => "纯音乐（无歌词）",
                "fallback_ok" => "原生获取失败，已回落网易云在线源（成功）",
                "fallback_fail" => "原生获取失败，已回落网易云在线源（失败）",
                _ => "",
            }
            .to_string();
        }
    }
    let info = lyric_info_inner(g, active);
    match info.status.as_str() {
        "ready" => "原生歌词",
        "pure" => "纯音乐（无歌词）",
        "loading" => "正在获取原生歌词",
        "fail" => "原生获取失败",
        _ => "",
    }
    .to_string()
}

fn status_label(g: &Inner, file_exists: bool, active: bool) -> String {
    if !g.installed || !file_exists {
        return "未安装".into();
    }
    if !g.enabled {
        return "已禁用".into();
    }
    if !connected_recently(g) {
        return if process_running("CloudMusic.exe") {
            "插件未连接".into()
        } else {
            "等待网易云启动".into()
        };
    }
    if !plugin_enabled(g) {
        return "插件数据桥开关已关闭".into();
    }
    let cur = crate::player::current_app();
    if !cur.is_empty() && !source_is_ncm_app(&cur) {
        return "当前播放来源不是网易云，未接管".into();
    }
    if active {
        if plugin_playing(g) {
            return "已接管（网易云正在播放）".into();
        }
        return "已连接但未播放".into();
    }
    if g.track.is_some() {
        "已连接但未播放".into()
    } else {
        "已连接但未播放".into()
    }
}

#[tauri::command]
pub fn ncm_status() -> NcmStatus {
    let latest = release_cached_info().map(|i| i.version).unwrap_or_default();
    let g = match inner().lock() {
        Ok(g) => g,
        Err(_) => {
            return NcmStatus {
                installed: false,
                file_exists: false,
                enabled: false,
                connected: false,
                data_bridge_on: false,
                active: false,
                playing: false,
                plugin_version: String::new(),
                plugin_installed_version: String::new(),
                plugin_latest_version: latest,
                plugin_update_available: false,
                ncm_version: String::new(),
                bn_version: String::new(),
                plugin_dir: String::new(),
                plugin_path: String::new(),
                status: "未安装".into(),
                lyric_status: String::new(),
                track_title: String::new(),
                track_artist: String::new(),
                install_stage: install_stage_now(),
            }
        }
    };
    let file_exists = plugin_exists(&g.plugin_path);
    let connected = connected_recently(&g);
    let hello = g.hello.clone().unwrap_or_default();
    let active = active();
    let track = g.track.clone().unwrap_or_default();
    let installed_ver = installed_plugin_version(&g.plugin_path, &g.plugin_dir);
    // 只读内存缓存，不在这里联网（这个命令被前端每秒轮询）
    let latest_info = release_cached_info();
    let latest = latest_info.as_ref().map(|i| i.version.clone()).unwrap_or_default();
    let update_available = !installed_ver.is_empty()
        && latest_info
            .as_ref()
            .map(|i| version_is_newer(&installed_ver, &i.version))
            .unwrap_or(false);
    NcmStatus {
        installed: g.installed,
        file_exists,
        enabled: g.enabled,
        connected,
        data_bridge_on: hello.enabled,
        active,
        playing: active && plugin_playing(&g),
        plugin_version: if hello.plugin_version.is_empty() {
            if file_exists {
                installed_ver.clone()
            } else {
                String::new()
            }
        } else {
            hello.plugin_version
        },
        plugin_installed_version: installed_ver,
        plugin_latest_version: latest,
        plugin_update_available: update_available,
        ncm_version: if hello.ncm_version.is_empty() {
            crate::ncm_enhance::detect_ncm_version()
        } else {
            hello.ncm_version
        },
        bn_version: detect_bn_version(),
        plugin_dir: g.plugin_dir.clone(),
        plugin_path: g.plugin_path.clone(),
        status: status_label(&g, file_exists, active),
        lyric_status: lyric_status_label(&g, active),
        track_title: track.title,
        track_artist: track.artist,
        install_stage: install_stage_now(),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct NcmConfigureResult {
    pub file_exists: bool,
    pub installed: bool,
}

#[tauri::command]
pub fn ncm_configure(
    enabled: bool,
    installed: bool,
    plugin_dir: String,
    plugin_path: String,
) -> NcmConfigureResult {
    let mut pp = plugin_path.trim().to_string();
    let mut file_exists = plugin_exists(&pp);
    // 插件包升级/手动换版本后文件名会变：插件目录里能扫到就自动纠正路径
    if !file_exists && installed {
        if let Some(found) = find_plugin_pkg(&plugin_dir) {
            pp = found.to_string_lossy().to_string();
            file_exists = true;
        }
    }
    if let Ok(mut g) = inner().lock() {
        g.enabled = enabled;
        g.installed = installed;
        g.plugin_dir = plugin_dir.trim().to_string();
        g.plugin_path = pp;
        if !enabled || !installed {
            ACTIVE.store(false, Ordering::Relaxed);
        }
    }
    write_discovery();
    NcmConfigureResult {
        file_exists,
        installed,
    }
}

/* ============================================================ 环境探测 / 安装 / 定位 */

fn process_running(exe: &str) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let target = exe.to_lowercase();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return false;
            };
            if snap == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e).is_ok();
            let mut found = false;
            while ok {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
                if name == target {
                    found = true;
                    break;
                }
                ok = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
            found
        }
    }
    #[cfg(not(windows))]
    {
        let _ = exe;
        false
    }
}

fn registry_value(root: windows::Win32::System::Registry::HKEY, path: &str, name: &str) -> Option<String> {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegOpenKeyExW, RegQueryValueExW, KEY_READ, REG_SZ, REG_EXPAND_SZ};
        let p: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let n: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut hkey = windows::Win32::System::Registry::HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(p.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
                return None;
            }
            let mut ty = windows::Win32::System::Registry::REG_VALUE_TYPE::default();
            let mut size: u32 = 0;
            let mut out = None;
            if RegQueryValueExW(hkey, PCWSTR(n.as_ptr()), None, Some(&mut ty), None, Some(&mut size)).is_ok()
                && (ty == REG_SZ || ty == REG_EXPAND_SZ)
                && size > 0
            {
                let mut buf = vec![0u8; size as usize];
                if RegQueryValueExW(
                    hkey,
                    PCWSTR(n.as_ptr()),
                    None,
                    Some(&mut ty),
                    Some(buf.as_mut_ptr()),
                    Some(&mut size),
                )
                .is_ok()
                {
                    let wide: Vec<u16> = buf
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .take_while(|&c| c != 0)
                        .collect();
                    out = Some(String::from_utf16_lossy(&wide));
                }
            }
            let _ = windows::Win32::System::Registry::RegCloseKey(hkey);
            out
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (root, path, name);
        None
    }
}

fn find_ncm_exe() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        let key = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\cloudmusic.exe";
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(p) = registry_value(root, key, "") {
                let path = PathBuf::from(p.trim_matches('"'));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    for p in [
        r"C:\Program Files (x86)\NetEase\CloudMusic\CloudMusic.exe",
        r"C:\Program Files\NetEase\CloudMusic\CloudMusic.exe",
    ] {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn file_version(path: &Path) -> String {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
        };
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let mut handle = 0u32;
            let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), Some(&mut handle));
            if size == 0 {
                return String::new();
            }
            let mut buf = vec![0u8; size as usize];
            if GetFileVersionInfoW(PCWSTR(wide.as_ptr()), 0, size, buf.as_mut_ptr() as *mut _).is_err() {
                return String::new();
            }
            let sub: Vec<u16> = "\\".encode_utf16().chain(std::iter::once(0)).collect();
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            if VerQueryValueW(
                buf.as_ptr() as *const _,
                PCWSTR(sub.as_ptr()),
                &mut ptr,
                &mut len,
            )
            .as_bool()
                && !ptr.is_null()
                && len as usize >= std::mem::size_of::<VS_FIXEDFILEINFO>()
            {
                let info = &*(ptr as *const VS_FIXEDFILEINFO);
                let ms = info.dwFileVersionMS;
                let ls = info.dwFileVersionLS;
                return format!(
                    "{}.{}.{}.{}",
                    ms >> 16,
                    ms & 0xffff,
                    ls >> 16,
                    ls & 0xffff
                );
            }
            String::new()
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        String::new()
    }
}

fn detect_ncm_version() -> String {
    find_ncm_exe()
        .map(|p| file_version(&p))
        .unwrap_or_default()
}

fn find_betterncm() -> (Option<PathBuf>, PathBuf) {
    let mut bases: Vec<PathBuf> = Vec::new();
    bases.push(PathBuf::from(r"C:\betterncm"));
    if let Some(appdata) = std::env::var_os("APPDATA") {
        bases.push(PathBuf::from(appdata).join("BetterNCM"));
        bases.push(PathBuf::from(std::env::var_os("APPDATA").unwrap()).join("betterncm"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        bases.push(PathBuf::from(local).join("BetterNCM"));
    }
    for base in &bases {
        let plugins = base.join("plugins");
        if plugins.is_dir() {
            return (Some(base.clone()), plugins);
        }
        if base.is_dir() {
            // 有 BetterNCM 本体文件但没有 plugins：安装时再建
            let has_dll = base.join("BetterNCMII.dll").is_file()
                || base.join("BetterNCM.dll").is_file()
                || base.join("BetterNCMLoader.dll").is_file();
            if has_dll {
                return (Some(base.clone()), plugins);
            }
        }
    }
    (None, PathBuf::from(r"C:\betterncm\plugins"))
}

fn detect_bn_version() -> String {
    let (base, _) = find_betterncm();
    let Some(base) = base else { return String::new() };
    for name in ["BetterNCMII.dll", "BetterNCM.dll", "BetterNCMLoader.dll"] {
        let p = base.join(name);
        if p.is_file() {
            let v = file_version(&p);
            if !v.is_empty() {
                return v;
            }
        }
    }
    String::new()
}

#[derive(Clone, Debug, Serialize)]
pub struct NcmEnvInfo {
    pub ncm_found: bool,
    pub ncm_path: String,
    pub ncm_version: String,
    pub bn_found: bool,
    pub bn_version: String,
    pub plugin_dir: String,
}

fn env_info_inner() -> NcmEnvInfo {
    let ncm = find_ncm_exe();
    let (bn_base, plugin_dir) = find_betterncm();
    NcmEnvInfo {
        ncm_found: ncm.is_some(),
        ncm_path: ncm
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        ncm_version: ncm.as_ref().map(|p| file_version(p)).unwrap_or_default(),
        bn_found: bn_base.is_some(),
        bn_version: detect_bn_version(),
        plugin_dir: plugin_dir.to_string_lossy().to_string(),
    }
}

#[tauri::command]
pub fn ncm_detect_env() -> NcmEnvInfo {
    env_info_inner()
}

#[tauri::command]
pub fn ncm_pick_plugin_dir() -> Option<String> {
    crate::settings_io::pick_folder("选择 BetterNCM 的插件目录（plugins）")
}

#[derive(Clone, Debug, Serialize)]
pub struct NcmInstallResult {
    pub ok: bool,
    /// 没找到 BetterNCM 目录、需要前端让用户手动选目录再装一次
    pub need_dir: bool,
    pub message: String,
    pub plugin_dir: String,
    pub plugin_path: String,
    pub plugin_version: String,
    pub ncm_version: String,
    pub bn_version: String,
}

fn normalize_plugins_dir(input: &str) -> PathBuf {
    let p = PathBuf::from(input.trim());
    if p.file_name().map(|n| n.to_string_lossy().eq_ignore_ascii_case("plugins")).unwrap_or(false) {
        return p;
    }
    let sub = p.join("plugins");
    if sub.is_dir() {
        return sub;
    }
    p
}

/* ------------------------------------------------ 远端 Release（下载式安装） */

#[derive(Clone, Debug, Default)]
struct ReleaseInfo {
    version: String,
    plugin_name: String,
    plugin_url: String,
    sha256: String,
}

struct ReleaseCache {
    at: Instant,
    ok: bool,
    info: Option<ReleaseInfo>,
}

/// 最新插件版本缓存：每次轮询状态都打 GitHub API 会被限流（匿名 60 次/小时）
static RELEASE: Mutex<Option<ReleaseCache>> = Mutex::new(None);
const RELEASE_OK_TTL: Duration = Duration::from_secs(30 * 60);
const RELEASE_FAIL_TTL: Duration = Duration::from_secs(5 * 60);

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// SHA-256（FIPS 180-4）：校验下载下来的插件包
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

fn github_get(url: &str, accept: &str, max: usize) -> Result<Vec<u8>, String> {
    let agent = crate::lyrics::build_agent(Duration::from_secs(8), Duration::from_secs(20));
    let resp = agent
        .get(url)
        .set("User-Agent", PLUGIN_UA)
        .set("Accept", accept)
        .call()
        .map_err(|e| format!("{e}"))?;
    let code = resp.status();
    if code != 200 {
        return Err(format!("HTTP {code}"));
    }
    let mut buf = Vec::new();
    resp.into_reader()
        .take((max + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{e}"))?;
    if buf.len() > max {
        return Err("响应过大".into());
    }
    Ok(buf)
}

/// 从 release JSON 解析资产：优先用 API 的 `digest`（`sha256:<hex>`），
/// 没有时用 Release 附带的 `.sha256` 文件内容。拿不到校验值就拒绝安装。
fn parse_release(v: &serde_json::Value, sha_file: Option<&str>) -> Result<ReleaseInfo, String> {
    let tag = v.get("tag_name").and_then(|x| x.as_str()).unwrap_or("").trim();
    let version = tag.trim_start_matches('v').trim().to_string();
    if version.is_empty() {
        return Err("Release 缺少版本号".into());
    }
    let want = format!("{PLUGIN_SLUG}-{version}.plugin");
    let assets = v
        .get("assets")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let mut plugin_url = String::new();
    let mut sha = String::new();
    for a in &assets {
        let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
        if name != want {
            continue;
        }
        plugin_url = a
            .get("browser_download_url")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if let Some(d) = a.get("digest").and_then(|x| x.as_str()) {
            if let Some(rest) = d.strip_prefix("sha256:") {
                sha = rest.trim().to_ascii_lowercase();
            }
        }
    }
    if plugin_url.is_empty() {
        return Err(format!("Release {tag} 里没有 {want} 资产"));
    }
    if sha.is_empty() {
        if let Some(text) = sha_file {
            sha = text
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
        }
    }
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("Release {tag} 没有可用的 SHA-256 校验值"));
    }
    Ok(ReleaseInfo {
        version,
        plugin_name: want,
        plugin_url,
        sha256: sha,
    })
}

fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    let url = format!("https://api.github.com/repos/{PLUGIN_REPO}/releases/latest");
    let buf = github_get(&url, "application/vnd.github+json", 512 * 1024)?;
    let v: serde_json::Value =
        serde_json::from_slice(&buf).map_err(|e| format!("解析 Release 信息失败：{e}"))?;
    match parse_release(&v, None) {
        Ok(info) => Ok(info),
        Err(first) => {
            // API 没给 digest：下载 Release 里的 .sha256 资产再试一次
            let sha_url = v
                .get("assets")
                .and_then(|x| x.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .find(|a| {
                            a.get("name")
                                .and_then(|n| n.as_str())
                                .map(|n| n.ends_with(".sha256"))
                                .unwrap_or(false)
                        })
                        .and_then(|a| a.get("browser_download_url"))
                        .and_then(|u| u.as_str())
                        .map(|s| s.to_string())
                });
            match sha_url {
                Some(su) => {
                    let text = github_get(&su, "application/octet-stream", 4096)?;
                    let text = String::from_utf8_lossy(&text).to_string();
                    parse_release(&v, Some(&text))
                }
                None => Err(first),
            }
        }
    }
}

fn release_cached_info() -> Option<ReleaseInfo> {
    RELEASE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|c| c.info.clone()))
}

/// 取最新插件信息：`force=false` 时走缓存（成功 30 分钟 / 失败 5 分钟）。
/// 查询失败时保留上一次成功的结果，返回 None 表示从未查到过。
fn latest_release(force: bool) -> Option<ReleaseInfo> {
    if !force {
        if let Ok(g) = RELEASE.lock() {
            if let Some(c) = g.as_ref() {
                let ttl = if c.ok { RELEASE_OK_TTL } else { RELEASE_FAIL_TTL };
                if c.at.elapsed() < ttl {
                    return c.info.clone();
                }
            }
        }
    }
    let res = fetch_latest_release();
    let (ok, info, err) = match res {
        Ok(i) => (true, Some(i), None),
        Err(e) => (false, release_cached_info(), Some(e)),
    };
    if let Ok(mut g) = RELEASE.lock() {
        *g = Some(ReleaseCache {
            at: Instant::now(),
            ok,
            info: info.clone(),
        });
    }
    if let Some(e) = err {
        log_warn(&format!("获取插件最新版本失败：{e}"));
    }
    info
}

/// 打开设置 / 手动点「检查更新」时调用：刷新一次最新插件版本。
/// 默认 30 秒内不重复打 GitHub；`force=true`（手动检查）时忽略节流强制联网。
#[tauri::command]
pub async fn ncm_check_update(force: Option<bool>) -> NcmStatus {
    let force = force.unwrap_or(false);
    let fresh = RELEASE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|c| c.at.elapsed() < Duration::from_secs(30)))
        .unwrap_or(false);
    if force || !fresh {
        let _ = tauri::async_runtime::spawn_blocking(|| latest_release(true)).await;
    }
    ncm_status()
}

fn ncm_install_fail(
    message: String,
    env: &NcmEnvInfo,
    plugins: Option<&Path>,
    version: &str,
) -> NcmInstallResult {
    NcmInstallResult {
        ok: false,
        need_dir: false,
        message,
        plugin_dir: plugins.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        plugin_path: String::new(),
        plugin_version: version.to_string(),
        ncm_version: env.ncm_version.clone(),
        bn_version: env.bn_version.clone(),
    }
}

/// 从 GitHub Release 下载插件包到软件数据目录 → 校验 SHA-256 → 放进 BetterNCM 插件目录 → 删掉下载的临时文件
fn install_from_release(plugins: &Path, env: &NcmEnvInfo) -> NcmInstallResult {
    let manual_hint = format!("也可以前往 {PLUGIN_RELEASES_URL} 手动下载安装");
    set_install_stage("downloading");
    let info = match latest_release(true) {
        Some(i) => i,
        None => {
            return ncm_install_fail(
                format!("获取插件最新版本失败，请检查网络后重试；{manual_hint}"),
                env,
                Some(plugins),
                "",
            )
        }
    };
    let pkg_name = info.plugin_name.clone();
    let Some(data) = crate::settings_io::data_dir() else {
        return ncm_install_fail(
            "找不到软件数据目录，无法下载插件".into(),
            env,
            Some(plugins),
            &info.version,
        );
    };
    let tmp_dir = data.join("ncm-plugin");
    let tmp = tmp_dir.join(format!("{pkg_name}.part"));
    let cleanup_tmp = || {
        let _ = std::fs::remove_file(&tmp);
        // 目录空了就顺手删掉，不留痕迹
        let _ = std::fs::remove_dir(&tmp_dir);
    };
    let _ = std::fs::create_dir_all(&tmp_dir);
    // 下载（最大 8MB，防止异常响应把内存吃满）
    let bytes = match github_get(&info.plugin_url, "application/octet-stream", 8 * 1024 * 1024) {
        Ok(b) => b,
        Err(e) => {
            cleanup_tmp();
            log_warn(&format!("插件下载失败：{e}"));
            return ncm_install_fail(
                format!("下载插件失败（{e}）。请检查网络后重试；{manual_hint}"),
                env,
                Some(plugins),
                &info.version,
            );
        }
    };
    // 先落到数据目录的临时文件，再校验（校验的是即将写进 BetterNCM 的这份字节）
    if let Err(e) = std::fs::write(&tmp, &bytes) {
        cleanup_tmp();
        return ncm_install_fail(
            format!("保存下载文件失败：{e}；{manual_hint}"),
            env,
            Some(plugins),
            &info.version,
        );
    }
    set_install_stage("verifying");
    let hash = hex_lower(&sha256(&bytes));
    if hash != info.sha256 {
        cleanup_tmp();
        log_warn(&format!(
            "插件包校验失败：期望 {}，实际 {hash}",
            info.sha256
        ));
        return ncm_install_fail(
            format!("下载的插件校验失败（SHA-256 不匹配），已取消安装；{manual_hint}"),
            env,
            Some(plugins),
            &info.version,
        );
    }
    if !(bytes.len() > 22 && bytes.starts_with(b"PK\x03\x04")) {
        cleanup_tmp();
        return ncm_install_fail(
            format!("下载的文件不是有效的插件包，已取消安装；{manual_hint}"),
            env,
            Some(plugins),
            &info.version,
        );
    }
    // 写进 BetterNCM 的插件目录：先写同目录临时文件再改名，避免留下半个包
    set_install_stage("installing");
    let target = plugins.join(&pkg_name);
    let staging = plugins.join(format!(".{pkg_name}.tmp"));
    let res = std::fs::create_dir_all(plugins)
        .and_then(|_| std::fs::write(&staging, &bytes))
        .and_then(|_| std::fs::rename(&staging, &target));
    if let Err(e) = res {
        let _ = std::fs::remove_file(&staging);
        cleanup_tmp();
        return ncm_install_fail(
            format!("写入插件目录失败：{e}"),
            env,
            Some(plugins),
            &info.version,
        );
    }
    // 安装完成：数据目录里的下载文件自动删除
    cleanup_tmp();
    // 清掉旧版本包，避免 BetterNCM 扫到两个同 slug 插件
    if let Ok(rd) = std::fs::read_dir(plugins) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if name == pkg_name {
                continue;
            }
            let is_old_pkg = name.starts_with(&format!("{PLUGIN_SLUG}-"))
                && name.to_ascii_lowercase().ends_with(".plugin");
            if is_old_pkg {
                let _ = std::fs::remove_file(ent.path());
            }
        }
    }
    // 清掉早期版本误装的裸目录（只删确认是我们的目录）
    let legacy = plugins.join(PLUGIN_SLUG);
    if legacy.is_dir() {
        let ours = std::fs::read_to_string(legacy.join("manifest.json"))
            .map(|m| m.contains(PLUGIN_SLUG))
            .unwrap_or(false)
            || legacy.join("bridge.json").is_file();
        if ours {
            let _ = std::fs::remove_dir_all(&legacy);
        }
    }
    let plugin_dir_s = plugins.to_string_lossy().to_string();
    let plugin_path_s = target.to_string_lossy().to_string();
    if let Ok(mut g) = inner().lock() {
        g.plugin_dir = plugin_dir_s.clone();
        g.plugin_path = plugin_path_s.clone();
        g.installed = true;
    }
    write_discovery();
    log_info(&format!(
        "插件 {} 已下载校验并安装到 {plugin_path_s}",
        info.version
    ));
    NcmInstallResult {
        ok: true,
        need_dir: false,
        message: "已下载并安装，重启网易云音乐后生效".into(),
        plugin_dir: plugin_dir_s,
        plugin_path: plugin_path_s,
        plugin_version: info.version,
        ncm_version: env.ncm_version.clone(),
        bn_version: env.bn_version.clone(),
    }
}

#[tauri::command]
pub async fn ncm_install_plugin(dir: Option<String>) -> NcmInstallResult {
    let env = env_info_inner();
    let plugins = match dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => normalize_plugins_dir(d),
        None => {
            let (bn_base, auto) = find_betterncm();
            if bn_base.is_none() && !auto.is_dir() {
                return NcmInstallResult {
                    ok: false,
                    need_dir: true,
                    message: "未检测到 BetterNCM（默认在 C://betterncm），请手动选择插件目录".into(),
                    plugin_dir: String::new(),
                    plugin_path: String::new(),
                    plugin_version: String::new(),
                    ncm_version: env.ncm_version,
                    bn_version: env.bn_version,
                };
            }
            auto
        }
    };
    let env2 = env.clone();
    let res = tauri::async_runtime::spawn_blocking(move || install_from_release(&plugins, &env2))
        .await
        .unwrap_or_else(|e| NcmInstallResult {
            ok: false,
            need_dir: false,
            message: format!("安装线程异常：{e}"),
            plugin_dir: String::new(),
            plugin_path: String::new(),
            plugin_version: String::new(),
            ncm_version: env.ncm_version,
            bn_version: env.bn_version,
        });
    set_install_stage("");
    res
}

/// 版本号比较：a 比 b 旧则 true（按数字段比较，如 1.0.4 < 1.0.5）
fn version_is_newer(a: &str, b: &str) -> bool {
    fn nums(v: &str) -> Vec<u64> {
        v.trim()
            .trim_start_matches('v')
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<u64>().ok())
            .collect()
    }
    let x = nums(a);
    let y = nums(b);
    for i in 0..x.len().max(y.len()) {
        let xi = *x.get(i).unwrap_or(&0);
        let yi = *y.get(i).unwrap_or(&0);
        if xi != yi {
            return xi < yi;
        }
    }
    false
}

/// 已安装插件的版本号：优先从 `.plugin` 文件名解析，旧目录安装则读 manifest.json
fn installed_plugin_version(plugin_path: &str, plugin_dir: &str) -> String {
    let mut p = PathBuf::from(plugin_path.trim());
    let is_pkg = p.is_file()
        && p.extension()
            .map(|e| e.eq_ignore_ascii_case("plugin"))
            .unwrap_or(false);
    if !is_pkg {
        match find_plugin_pkg(plugin_dir) {
            Some(found) => p = found,
            None => return String::new(),
        }
    }
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if let Some(rest) = stem.strip_prefix(&format!("{PLUGIN_SLUG}-")) {
        if !rest.is_empty() {
            return rest.to_string();
        }
    }
    if let Ok(text) = std::fs::read_to_string(p.join("manifest.json")) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(ver) = v.get("version").and_then(|x| x.as_str()) {
                return ver.to_string();
            }
        }
    }
    String::new()
}

/// 在插件目录里找我们的 .plugin 包（用于路径被改名的兜底）
fn find_plugin_pkg(plugin_dir: &str) -> Option<PathBuf> {
    let dir = Path::new(plugin_dir.trim());
    if plugin_dir.trim().is_empty() || !dir.is_dir() {
        return None;
    }
    let rd = std::fs::read_dir(dir).ok()?;
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with(PLUGIN_SLUG)
            && name.to_ascii_lowercase().ends_with(".plugin")
            && ent.path().is_file()
        {
            return Some(ent.path());
        }
    }
    None
}

/// 在资源管理器里定位插件目录（选中该文件夹，不删除任何文件）
#[tauri::command]
pub fn ncm_plugin_location(path: String) -> bool {
    let p = PathBuf::from(path.trim());
    if p.as_os_str().is_empty() || !p.exists() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let arg = format!("/select,\"{}\"", p.to_string_lossy());
        let ok = std::process::Command::new("explorer.exe")
            .raw_arg(arg)
            .spawn()
            .is_ok();
        return ok;
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 正常退出时清理发现文件（插件下次重连会重新读）。
pub fn shutdown() {
    if let Some(p) = discovery_path() {
        let _ = std::fs::remove_file(p);
    }
    let plugin_path = inner()
        .lock()
        .map(|g| g.plugin_path.clone())
        .unwrap_or_default();
    if !plugin_path.trim().is_empty() {
        let _ = std::fs::remove_file(Path::new(plugin_path.trim()).join("bridge.json"));
    }
    let plugin_dir = inner()
        .lock()
        .map(|g| g.plugin_dir.clone())
        .unwrap_or_default();
    if let Some(rt) = runtime_plugin_dir(&plugin_dir) {
        let _ = std::fs::remove_file(rt.join("bridge.json"));
    }
}

/* ============================================================ 测试 */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_and_installed_version() {
        assert!(version_is_newer("1.0.4", "1.0.5"));
        assert!(!version_is_newer("1.0.5", "1.0.5"));
        assert!(!version_is_newer("1.0.6", "1.0.5"));
        assert!(version_is_newer("1.0.9", "1.0.10"));
        let dir = std::env::temp_dir().join("lf_ncm_ver_test");
        let _ = std::fs::create_dir_all(&dir);
        let pkg = dir.join("lyricsfloat-enhance-1.0.4.plugin");
        std::fs::write(&pkg, b"PK").unwrap();
        assert_eq!(installed_plugin_version(&pkg.to_string_lossy(), ""), "1.0.4");
        let _ = std::fs::remove_file(&pkg);
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            hex_lower(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_lower(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_lower(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn cover_thumb_url_appends_param_once() {
        assert_eq!(
            cover_thumb_url("https://p4.music.126.net/a==/1.jpg"),
            "https://p4.music.126.net/a==/1.jpg?param=320y320"
        );
        assert_eq!(
            cover_thumb_url("https://p4.music.126.net/a==/1.jpg?x=1"),
            "https://p4.music.126.net/a==/1.jpg?x=1&param=320y320"
        );
        // 地址里已经带 param 的不重复加
        let u = "https://p4.music.126.net/a==/1.jpg?param=200y200";
        assert_eq!(cover_thumb_url(u), u);
    }

    #[test]
    fn parse_release_prefers_digest_then_sha_file() {
        let digest = "a".repeat(64);
        // 有 API digest：不需要 .sha256 文件
        let v = serde_json::json!({
            "tag_name": "v1.2.3",
            "assets": [
                { "name": "lyricsfloat-enhance-1.2.3.plugin", "browser_download_url": "https://example.com/p.plugin", "digest": format!("sha256:{digest}") },
                { "name": "lyricsfloat-enhance-1.2.3.plugin.sha256", "browser_download_url": "https://example.com/p.sha256" }
            ]
        });
        let info = parse_release(&v, None).expect("parse");
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.plugin_name, "lyricsfloat-enhance-1.2.3.plugin");
        assert_eq!(info.plugin_url, "https://example.com/p.plugin");
        assert_eq!(info.sha256, digest);

        // 没有 digest：用 .sha256 文本（sha256sum 格式带文件名）
        let sha_b = "b".repeat(64);
        let v2 = serde_json::json!({
            "tag_name": "v1.2.3",
            "assets": [
                { "name": "lyricsfloat-enhance-1.2.3.plugin", "browser_download_url": "https://example.com/p.plugin" }
            ]
        });
        assert!(parse_release(&v2, None).is_err());
        let info2 = parse_release(&v2, Some(&format!("{sha_b}  lyricsfloat-enhance-1.2.3.plugin\n"))).expect("parse sha file");
        assert_eq!(info2.sha256, sha_b);

        // 资产名和版本对不上：报错
        let v3 = serde_json::json!({ "tag_name": "v2.0.0", "assets": [] });
        assert!(parse_release(&v3, None).is_err());
    }

    #[test]
    fn plugin_exists_accepts_pkg_and_legacy_dir() {
        assert!(!plugin_exists(""));
        let dir = std::env::temp_dir().join("lf_ncm_test_plugins");
        let _ = std::fs::create_dir_all(&dir);
        let pkg = dir.join("lyricsfloat-enhance-1.0.1.plugin");
        std::fs::write(&pkg, b"PK").unwrap();
        assert!(plugin_exists(&pkg.to_string_lossy()));
        let other = dir.join("other-1.0.0.plugin");
        std::fs::write(&other, b"PK").unwrap();
        assert!(!plugin_exists(&other.to_string_lossy()));
        let legacy = dir.join("lyricsfloat-enhance");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("manifest.json"), "{}").unwrap();
        assert!(plugin_exists(&legacy.to_string_lossy()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha1_and_ws_accept_match_rfc() {
        // RFC 6455 示例：key dGhlIHNhbXBsZSBub25jZQ== → accept s3pPLMBiTxaQ9kYGzzhZRbK+xOo=
        assert_eq!(
            ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        // sha1("abc") 的已知值
        let h = sha1(b"abc");
        let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn ws_frame_roundtrip() {
        let payload = b"{\"type\":\"hello\",\"token\":\"abc\"}";
        let frame = encode_ws_frame(0x1, payload);
        let (op, got, used) = parse_ws_frame(&frame).expect("parse");
        assert_eq!(op, 1);
        assert_eq!(got, payload);
        assert_eq!(used, frame.len());

        // 客户端带掩码的帧
        let raw = b"hi";
        let mask = [1u8, 2, 3, 4];
        let mut masked = vec![0x81, 0x80 | raw.len() as u8];
        masked.extend_from_slice(&mask);
        for (i, b) in raw.iter().enumerate() {
            masked.push(b ^ mask[i % 4]);
        }
        let (op2, got2, _) = parse_ws_frame(&masked).expect("parse masked");
        assert_eq!(op2, 1);
        assert_eq!(got2, raw);
    }

    #[test]
    fn takeover_decision_matrix() {
        // 全部满足才接管
        assert!(can_takeover(true, true, true, true, true, true));
        // 任一条件不满足都不接管
        assert!(!can_takeover(false, true, true, true, true, true));
        assert!(!can_takeover(true, false, true, true, true, true));
        assert!(!can_takeover(true, true, false, true, true, true));
        assert!(!can_takeover(true, true, true, false, true, true));
        assert!(!can_takeover(true, true, true, true, false, true));
        assert!(!can_takeover(true, true, true, true, true, false));
    }

    #[test]
    fn source_detection_for_ncm() {
        assert!(source_is_ncm_app("CloudMusic.exe"));
        assert!(source_is_ncm_app("网易云音乐"));
        assert!(!source_is_ncm_app("Spotify.exe"));
        assert!(!source_is_ncm_app(""));
    }

    #[test]
    fn lyric_status_prefers_pure_and_ready() {
        let mut g = Inner {
            enabled: true,
            installed: true,
            plugin_path: String::new(),
            plugin_dir: String::new(),
            hello: Some(HelloInfo {
                plugin_version: "1.0.0".into(),
                ncm_version: "2.10.13".into(),
                enabled: true,
            }),
            connected: true,
            last_seen: Some(Instant::now()),
            track: Some(NcmTrack {
                song_id: "123".into(),
                title: "t".into(),
                artist: "a".into(),
                duration_ms: 200000.0,
                ..Default::default()
            }),
            state: Some(PlayInfo {
                playing: true,
                pos_ms: 1000.0,
                rate: 1.0,
                at: Instant::now(),
            }),
            lyric: Some(PluginLyric {
                song_id: "123".into(),
                lrc: "[00:01.00] hi".into(),
                status: "ready".into(),
                ..Default::default()
            }),
            lyric_report: None,
            pending: HashMap::new(),
        };
        let info = lyric_info_inner(&g, true);
        assert_eq!(info.status, "ready");
        assert_eq!(info.lrc, "[00:01.00] hi");

        g.lyric = Some(PluginLyric {
            song_id: "123".into(),
            pure_music: true,
            status: "pure".into(),
            ..Default::default()
        });
        let info2 = lyric_info_inner(&g, true);
        assert_eq!(info2.status, "pure");
        assert!(info2.pure_music);

        g.lyric = Some(PluginLyric {
            song_id: "123".into(),
            status: "fetching".into(),
            ..Default::default()
        });
        assert_eq!(lyric_info_inner(&g, true).status, "loading");

        g.lyric = Some(PluginLyric {
            song_id: "123".into(),
            status: "fail".into(),
            ..Default::default()
        });
        assert_eq!(lyric_info_inner(&g, true).status, "fail");
    }
}
