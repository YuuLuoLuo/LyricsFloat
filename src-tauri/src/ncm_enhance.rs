//! 网易云增强模块（实验性）：BetterNCM 数据桥。
//!
//! 架构（与 `future.md` 一致，入口改到实验性设置）：
//! - 本机回环 WebSocket 服务（127.0.0.1 随机端口 + 随机 token，发现文件写在应用数据目录，
//!   同时写到已安装插件目录的 `bridge.json`）；
//! - BetterNCM 插件（仓库 `ncm-plugin/`，安装时从内嵌资源释放成 `plugins/lyricsfloat-enhance/`）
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

pub const PLUGIN_VERSION: &str = "1.0.10";
const PLUGIN_SLUG: &str = "lyricsfloat-enhance";
const MANIFEST_JSON: &str = include_str!("../../ncm-plugin/manifest.json");
const PLUGIN_JS: &str = include_str!("../../ncm-plugin/main.js");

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
            let dt = self.at.elapsed().as_secs_f64().min(5.0);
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

fn connected_recently(g: &Inner) -> bool {
    g.connected
        && g.last_seen
            .map(|t| t.elapsed() < Duration::from_secs(6))
            .unwrap_or(false)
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

/// 没有 SMTC 会话时（例如网易云未注册 SMTC），若插件已连接、在播且播放来源允许网易云，
/// 由插件数据单独造一份快照。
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
        (Some(t), Some(s)) if s.playing => (t, s.clone()),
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
        playing: true,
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

/// 下载插件给的封面地址并转成 data URL（接管时给 `now_cover` 用）
pub fn cover_data_url() -> Option<String> {
    let url = current_cover_url()?;
    if let Ok(g) = COVER_CACHE.lock() {
        if let Some((u, data)) = g.as_ref() {
            if *u == url {
                return Some(data.clone());
            }
        }
    }
    let agent = crate::lyrics::build_agent(Duration::from_secs(5), Duration::from_secs(8));
    let resp = match agent
        .get(&url)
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
    if let Err(e) = resp.into_reader().take(3 * 1024 * 1024).read_to_end(&mut bytes) {
        log_warn(&format!("封面读取失败（{url}）：{e}"));
        return None;
    }
    if bytes.is_empty() {
        log_warn(&format!("封面为空（{url}）"));
        return None;
    }
    // 网易云 CDN 有时会返回错误页；不是图片就当作失败，交给 SMTC 兜底
    let is_img = bytes.starts_with(&[0xFF, 0xD8]) || bytes.starts_with(&[0x89, b'P', b'N', b'G'])
        || bytes.starts_with(b"GIF8") || bytes.starts_with(b"BM")
        || (bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP");
    if !is_img {
        log_warn(&format!("封面不是图片（{url}，{} 字节）", bytes.len()));
        return None;
    }
    let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.starts_with(b"BM") {
        "image/bmp"
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    };
    let data = format!("data:{mime};base64,{}", b64_encode(&bytes));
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
                plugin_latest_version: PLUGIN_VERSION.into(),
                plugin_update_available: false,
                ncm_version: String::new(),
                bn_version: String::new(),
                plugin_dir: String::new(),
                plugin_path: String::new(),
                status: "未安装".into(),
                lyric_status: String::new(),
                track_title: String::new(),
                track_artist: String::new(),
            }
        }
    };
    let file_exists = plugin_exists(&g.plugin_path);
    let connected = connected_recently(&g);
    let hello = g.hello.clone().unwrap_or_default();
    let active = active();
    let track = g.track.clone().unwrap_or_default();
    let installed_ver = installed_plugin_version(&g.plugin_path, &g.plugin_dir);
    let update_available = !installed_ver.is_empty() && version_is_newer(&installed_ver, PLUGIN_VERSION);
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
                PLUGIN_VERSION.into()
            } else {
                String::new()
            }
        } else {
            hello.plugin_version
        },
        plugin_installed_version: installed_ver,
        plugin_latest_version: PLUGIN_VERSION.into(),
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

#[tauri::command]
pub fn ncm_install_plugin(dir: Option<String>) -> NcmInstallResult {
    let env = env_info_inner();
    let plugins = match dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => normalize_plugins_dir(d),
        None => {
            let (bn_base, auto) = find_betterncm();
            if bn_base.is_none() && !auto.is_dir() {
                return NcmInstallResult {
                    ok: false,
                    message: "未检测到 BetterNCM（默认在 C:\\betterncm），请手动选择插件目录".into(),
                    plugin_dir: String::new(),
                    plugin_path: String::new(),
                    plugin_version: PLUGIN_VERSION.into(),
                    ncm_version: env.ncm_version,
                    bn_version: env.bn_version,
                };
            }
            auto
        }
    };
    // BetterNCM 只识别 plugins 目录下的 .plugin 压缩包（启动时解包到 plugins_runtime/<slug>/ 运行），
    // 裸目录不会被扫描到，所以这里打一个 store 方式的 zip 包写入
    let pkg_name = format!("{PLUGIN_SLUG}-{PLUGIN_VERSION}.plugin");
    let target = plugins.join(&pkg_name);
    let zip = build_plugin_zip(&[
        ("manifest.json", MANIFEST_JSON.as_bytes()),
        ("main.js", PLUGIN_JS.as_bytes()),
    ]);
    let write_res = std::fs::create_dir_all(&plugins).and_then(|_| std::fs::write(&target, &zip));
    if let Err(e) = write_res {
        return NcmInstallResult {
            ok: false,
            message: format!("写入插件文件失败：{e}"),
            plugin_dir: plugins.to_string_lossy().to_string(),
            plugin_path: target.to_string_lossy().to_string(),
            plugin_version: PLUGIN_VERSION.into(),
            ncm_version: env.ncm_version,
            bn_version: env.bn_version,
        };
    }
    // 清掉同名的旧版本包，避免 BetterNCM 扫到两个同 slug 插件
    if let Ok(rd) = std::fs::read_dir(&plugins) {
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
    log_info(&format!("插件已安装到 {plugin_path_s}"));
    NcmInstallResult {
        ok: true,
        message: "已安装，重启网易云音乐后生效".into(),
        plugin_dir: plugin_dir_s,
        plugin_path: plugin_path_s,
        plugin_version: PLUGIN_VERSION.into(),
        ncm_version: env.ncm_version,
        bn_version: env.bn_version,
    }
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

/// 构建 BetterNCM 的 `.plugin` 包（标准 ZIP，store 不压缩，避免引入额外依赖）
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn build_plugin_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    // 固定时间戳 1980-01-01 00:00，保证产物可复现
    let dos_time: u16 = 0;
    let dos_date: u16 = 0x0021;
    for (name, data) in entries {
        let name_b = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;
        let offset = out.len() as u32;
        // 本地文件头
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // method 0 = store
        out.extend_from_slice(&dos_time.to_le_bytes());
        out.extend_from_slice(&dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(data);
        // 中央目录项
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&dos_time.to_le_bytes());
        central.extend_from_slice(&dos_date.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        central.extend_from_slice(&0u32.to_le_bytes()); // external attr
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_b);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    // 目录结束记录
    let n = entries.len() as u16;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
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
    fn plugin_zip_is_valid_store_archive() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let zip = build_plugin_zip(&[
            ("manifest.json", MANIFEST_JSON.as_bytes()),
            ("main.js", PLUGIN_JS.as_bytes()),
        ]);
        assert_eq!(&zip[0..4], &[0x50, 0x4b, 0x03, 0x04]);
        let n = zip.len();
        assert_eq!(&zip[n - 22..n - 18], &[0x50, 0x4b, 0x05, 0x06]);
        let count = u16::from_le_bytes([zip[n - 12], zip[n - 11]]);
        assert_eq!(count, 2);
        assert!(zip.windows(13).any(|w| w == b"manifest.json"));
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
