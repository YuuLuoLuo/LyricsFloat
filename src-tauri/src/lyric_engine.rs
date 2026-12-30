//! 后端歌词引擎：唯一的取词 / 解析 / 时钟 / 封面 / 任务栏视图数据源。
//!
//! 词板页面只渲染 + 交互；任务栏歌词直接由本模块驱动 `tray_native`。
//! 线程模型：
//! - 主循环线程（`spawn`）每 ~50ms 读一次 `player::LATEST`，维护状态、时钟、
//!   任务栏视图与封面；网络取词和封面解码放在临时工作线程，结果经 channel 回到主循环。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::cover::{self, CoverData};
use crate::lyric_parse::{
    apply_offset, current_index, merge_translation, parse_lrc, parse_yrc, pin_placeholder_lines,
    synthesize_words, LyricDoc, PIN_END_MS,
};
use crate::lyrics::{self, SearchQuery, SourceSpec};
use crate::player::NowPlaying;

/// 与前端 `LyricStage` 的换行迟滞保持一致：词板换句要过了下一句起点 150ms 才切，
/// 任务栏也用同一延迟，否则任务栏会看着比词板快半拍。
const TRAY_LINE_HYST_MS: f64 = 150.0;
/// 网易云增强原生歌词最长等待：插件迟迟不回结果（渲染进程跨域失败/请求卡住）时
/// 由本进程直接按歌曲 ID 取原生歌词，再失败才回落在线搜索
const NCM_NATIVE_WAIT: Duration = Duration::from_millis(1500);

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct MatchEntry {
    pub title: String,
    pub artist: String,
    pub pick: String,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EngineConfig {
    #[serde(default)]
    pub sources: Vec<SourceSpec>,
    #[serde(default)]
    pub offset_ms: f64,
    #[serde(default)]
    pub title_clean: Option<bool>,
    #[serde(default)]
    pub picks: HashMap<String, String>,
    #[serde(default)]
    pub matches: HashMap<String, MatchEntry>,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct TrackState {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub app: String,
    pub duration: f64,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct CoverState {
    pub data_url: String,
    pub color: String,
    pub key: String,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct LyricState {
    pub track: TrackState,
    pub doc: Option<LyricDoc>,
    pub source: String,
    pub source_id: String,
    pub notice: String,
    pub loading: bool,
    pub fetching: bool,
    pub ncm_active: bool,
    pub playing: bool,
    pub position: f64,
    pub kind: String,
    pub cover: CoverState,
}

static CONFIG: Mutex<Option<EngineConfig>> = Mutex::new(None);
static SNAPSHOT: Mutex<Option<LyricState>> = Mutex::new(None);
static CFG_GEN: AtomicU64 = AtomicU64::new(0);
static RELOAD_GEN: AtomicU64 = AtomicU64::new(0);

fn current_cfg() -> EngineConfig {
    CONFIG.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
}

fn publish_state(st: &mut Eng) {
    let snap = LyricState {
        track: st.track.clone(),
        doc: st.doc.clone(),
        source: st.source.clone(),
        source_id: st.source_id.clone(),
        notice: st.notice.clone(),
        loading: st.loading,
        fetching: st.fetching,
        ncm_active: st.ncm_active,
        playing: st.playing,
        position: st.last_pos,
        kind: st.kind.clone(),
        cover: st.cover.clone(),
    };
    if let Ok(mut g) = SNAPSHOT.lock() {
        *g = Some(snap.clone());
    }
    let _ = st.app.emit("lyric-state", &snap);
}

#[tauri::command]
pub fn lyric_state_get() -> LyricState {
    SNAPSHOT
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

#[tauri::command]
pub fn lyric_engine_configure(cfg: EngineConfig) {
    if let Ok(mut g) = CONFIG.lock() {
        *g = Some(cfg);
    }
    CFG_GEN.fetch_add(1, Ordering::SeqCst);
}

#[tauri::command]
pub fn lyric_engine_reload() {
    RELOAD_GEN.fetch_add(1, Ordering::SeqCst);
}

#[derive(Clone)]
struct RawLyric {
    lrc: String,
    trans: String,
    yrc: String,
}

enum Msg {
    Fetch {
        token: u64,
        key: String,
        raw: Option<RawLyric>,
        source: String,
        source_id: String,
        notice: String,
    },
    Cover {
        token: u64,
        key: String,
        data: Option<CoverData>,
        url: String,
    },
}

#[derive(Clone)]
struct TrayPushed {
    text: String,
    key: u64,
    color: String,
    second: String,
    title: String,
    artist: String,
    playing: bool,
    cover_key: String,
}

struct Eng {
    app: AppHandle,
    cfg: EngineConfig,
    cfg_gen: u64,
    reload_gen: u64,
    offset_applied: f64,

    token: u64,
    cover_token: u64,
    track_key: String,
    track: TrackState,
    has_track: bool,
    raw: Option<RawLyric>,
    doc: Option<LyricDoc>,
    source: String,
    source_id: String,
    notice: String,
    loading: bool,
    ncm_active: bool,

    loaded_key: String,
    loaded_sig: String,
    fetching: bool,
    fail_count: u32,
    retry_at: Option<Instant>,
    ncm_retry_at: Option<Instant>,
    /// 原生歌词开始等待的时刻：插件一直不回结果时据此超时回落在线源
    ncm_wait_at: Option<Instant>,

    last_pos: f64,
    last_pos_at: Instant,
    playing: bool,
    kind: String,
    duration: f64,

    cover: CoverState,
    cover_pending: bool,
    cover_tries: u32,
    cover_retry_at: Option<Instant>,
    cover_rgba: Option<Vec<u8>>,

    tray_pushed: Option<TrayPushed>,
    tray_style_gen: u64,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

fn track_key_of(np: &NowPlaying) -> String {
    format!("{}\u{1}{}", np.title, np.artist)
}

fn source_sig(sources: &[SourceSpec]) -> String {
    sources
        .iter()
        .map(|s| match &s.custom {
            Some(c) => format!(
                "{}#{}#{}",
                s.id,
                s.path,
                serde_json::to_string(c).unwrap_or_default()
            ),
            None => format!("{}#{}", s.id, s.path),
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn build_doc(raw: &RawLyric, offset_ms: f64, ncm_active: bool) -> Option<LyricDoc> {
    let use_yrc = !raw.yrc.trim().is_empty();
    let primary = if use_yrc { &raw.yrc } else { &raw.lrc };
    if primary.trim().is_empty() {
        return None;
    }
    let mut doc = if use_yrc {
        let y = parse_yrc(primary, None);
        if !raw.lrc.trim().is_empty() {
            let plain = parse_lrc(&raw.lrc, None);
            if (y.lines.len() as f64) < (plain.lines.len() as f64) * 0.8 {
                plain
            } else {
                y
            }
        } else {
            y
        }
    } else {
        parse_lrc(primary, None)
    };
    if !raw.trans.trim().is_empty() {
        doc = merge_translation(doc, &raw.trans);
    }
    doc = synthesize_words(doc);
    let off = if ncm_active { 0.0 } else { offset_ms };
    let mut doc = apply_offset(doc, off);
    pin_placeholder_lines(&mut doc);
    Some(doc)
}

impl Eng {
    fn next_retry_delay(&self) -> Duration {
        let exp = self.fail_count.saturating_sub(1).min(4);
        Duration::from_millis((2000u64 * 2u64.pow(exp)).min(30_000))
    }

    fn active_choice(&self, key: &str) -> (String, Option<SearchQuery>, String) {
        if let Some(m) = self.cfg.matches.get(key) {
            let q = SearchQuery {
                title: m.title.trim().to_string(),
                artist: m.artist.trim().to_string(),
            };
            return (m.pick.clone(), Some(q), format!("{}\u{1}{}", m.title, m.artist));
        }
        let pick = self.cfg.picks.get(key).cloned().unwrap_or_default();
        (pick, None, String::new())
    }

    fn clear_track_state(&mut self) {
        self.token += 1;
        self.cover_token += 1;
        self.track_key.clear();
        self.track = TrackState::default();
        self.raw = None;
        self.doc = None;
        self.source.clear();
        self.source_id.clear();
        self.notice.clear();
        self.loading = false;
        self.ncm_active = false;
        self.loaded_key.clear();
        self.loaded_sig.clear();
        self.fetching = false;
        self.fail_count = 0;
        self.retry_at = None;
        self.ncm_retry_at = None;
        self.ncm_wait_at = None;
        self.cover = CoverState::default();
        self.cover_pending = false;
        self.cover_tries = 0;
        self.cover_retry_at = None;
        self.cover_rgba = None;
    }

    fn switch_track(&mut self, np: &NowPlaying, now: Instant) {
        let key = track_key_of(np);
        self.token += 1;
        self.cover_token += 1;
        self.track_key = key.clone();
        self.track = TrackState {
            title: np.title.clone(),
            artist: np.artist.clone(),
            album: np.album.clone(),
            app: np.app.clone(),
            duration: np.duration,
        };
        self.raw = None;
        self.doc = None;
        self.source.clear();
        self.source_id.clear();
        self.notice.clear();
        self.loading = true;
        self.ncm_active = np.ncm_active;
        self.loaded_key.clear();
        self.loaded_sig.clear();
        self.fetching = false;
        self.fail_count = 0;
        self.retry_at = None;
        self.ncm_retry_at = None;
        self.ncm_wait_at = None;
        self.cover = CoverState::default();
        self.cover_pending = false;
        self.cover_tries = 0;
        self.cover_retry_at = Some(now);
        self.cover_rgba = None;
        self.publish();
    }

    fn publish(&mut self) {
        publish_state(self);
    }

    fn spawn_fetch(&mut self, np: &NowPlaying, fallback_netease: bool, now: Instant) {
        let token = self.token;
        let key = self.track_key.clone();
        let title = np.title.clone();
        let artist = np.artist.clone();
        let duration = np.duration;
        let cfg = self.cfg.clone();
        let (pick, query, _) = self.active_choice(&key);
        let sources = if fallback_netease {
            vec![SourceSpec {
                id: "netease".into(),
                kind: "builtin".into(),
                path: String::new(),
                name: "网易云".into(),
                custom: None,
            }]
        } else {
            cfg.sources.clone()
        };
        let tx = self.tx.clone();
        self.fetching = true;
        self.retry_at = None;
        self.ncm_retry_at = None;
        if !fallback_netease {
            self.ncm_wait_at = None;
        }
        self.loaded_key = key.clone();
        let _ = now;
        std::thread::spawn(move || {
            let pick_arg = if fallback_netease { String::new() } else { pick };
            let query_arg = if fallback_netease { None } else { query };
            let payload = lyrics::fetch_sync(
                &title,
                &artist,
                duration,
                &sources,
                &pick_arg,
                query_arg.as_ref(),
            );
            let (raw, source, source_id, notice) = match payload {
                Some(p) => {
                    let raw = RawLyric {
                        lrc: p.lrc,
                        trans: p.trans,
                        yrc: p.yrc,
                    };
                    let doc_empty = build_doc(&raw, 0.0, false).is_none();
                    if fallback_netease {
                        let sid = if p.source_id.is_empty() {
                            "netease".to_string()
                        } else {
                            p.source_id.clone()
                        };
                        crate::ncm_enhance::ncm_report_lyric(
                            crate::ncm_enhance::ncm_lyric_info().song_id,
                            "fallback_ok".into(),
                        );
                        crate::logbuf::info(&format!(
                            "歌词已装载：{title}（原生失败，已回落网易云在线源，{} 行）",
                            build_doc(&raw, 0.0, false).map(|d| d.lines.len()).unwrap_or(0)
                        ));
                        (
                            Some(raw),
                            "网易云在线源（回落）".to_string(),
                            sid,
                            if doc_empty { "歌词内容为空".to_string() } else { String::new() },
                        )
                    } else {
                        crate::logbuf::info(&format!(
                            "歌词已装载：{title}（{}，{} 行）",
                            p.source,
                            build_doc(&raw, 0.0, false).map(|d| d.lines.len()).unwrap_or(0)
                        ));
                        (
                            Some(raw),
                            p.source,
                            p.source_id,
                            if doc_empty { "歌词内容为空".to_string() } else { String::new() },
                        )
                    }
                }
                None => {
                    let n = sources.len();
                    let notice = if fallback_netease {
                        let _ = crate::ncm_enhance::ncm_report_lyric(
                            crate::ncm_enhance::ncm_lyric_info().song_id,
                            "fallback_fail".into(),
                        );
                        format!("没有找到《{title}》的歌词")
                    } else if n == 0 {
                        "所有歌词源都已停用".to_string()
                    } else {
                        format!("没有找到《{title}》的歌词")
                    };
                    let sig = sources
                        .iter()
                        .map(|s| s.id.as_str())
                        .collect::<Vec<_>>()
                        .join(" → ");
                    crate::logbuf::warn(&format!(
                        "歌词为空：{title} - {artist}（词源：{}）",
                        if sig.is_empty() { "无".into() } else { sig }
                    ));
                    (None, String::new(), String::new(), notice)
                }
            };
            let _ = tx.send(Msg::Fetch {
                token,
                key,
                raw,
                source,
                source_id,
                notice,
            });
            // 让 worker 线程也能尽早释放
            let _ = fallback_netease;
        });
        // 推送一次 searching 状态（前端词源按钮据此上锁）
        self.publish();
    }

    /// 网易云增强下插件拿不到原生歌词时的兜底：
    /// 先用歌单里的网易云歌曲 ID 由本进程直接取原生歌词（不依赖网易云渲染进程的网络），
    /// 仍取不到再回落网易云在线搜索。
    fn spawn_ncm_fallback(&mut self, np: &NowPlaying, song_id: String, now: Instant) {
        let token = self.token;
        let key = self.track_key.clone();
        let title = np.title.clone();
        let artist = np.artist.clone();
        let duration = np.duration;
        let tx = self.tx.clone();
        self.fetching = true;
        self.retry_at = None;
        self.ncm_retry_at = None;
        self.loaded_key = key.clone();
        let _ = now;
        std::thread::spawn(move || {
            let sid = song_id.trim().to_string();
            if !sid.is_empty() {
                if let Some(p) = lyrics::fetch_netease_by_id(&sid) {
                    let raw = RawLyric {
                        lrc: p.lrc,
                        trans: p.trans,
                        yrc: p.yrc,
                    };
                    let lines = build_doc(&raw, 0.0, false)
                        .map(|d| d.lines.len())
                        .unwrap_or(0);
                    let doc_empty = lines == 0;
                    crate::ncm_enhance::ncm_report_lyric(sid.clone(), "native".into());
                    crate::logbuf::info(&format!(
                        "歌词已装载：{title}（网易云增强：按歌曲 ID 直取原生歌词，{lines} 行）"
                    ));
                    let _ = tx.send(Msg::Fetch {
                        token,
                        key,
                        raw: Some(raw),
                        source: "网易云增强".into(),
                        source_id: "ncm".into(),
                        notice: if doc_empty {
                            "歌词内容为空".to_string()
                        } else {
                            String::new()
                        },
                    });
                    return;
                }
            }
            // 直取也失败：按歌名/歌手回落网易云在线词源
            let sources = vec![SourceSpec {
                id: "netease".into(),
                kind: "builtin".into(),
                path: String::new(),
                name: "网易云".into(),
                custom: None,
            }];
            let payload = lyrics::fetch_sync(&title, &artist, duration, &sources, "", None);
            let (raw, source, source_id, notice) = match payload {
                Some(p) => {
                    let raw = RawLyric {
                        lrc: p.lrc,
                        trans: p.trans,
                        yrc: p.yrc,
                    };
                    let lines = build_doc(&raw, 0.0, false)
                        .map(|d| d.lines.len())
                        .unwrap_or(0);
                    let doc_empty = lines == 0;
                    crate::ncm_enhance::ncm_report_lyric(sid.clone(), "fallback_ok".into());
                    crate::logbuf::info(&format!(
                        "歌词已装载：{title}（原生失败，已回落网易云在线源，{lines} 行）"
                    ));
                    (
                        Some(raw),
                        "网易云在线源（回落）".to_string(),
                        if p.source_id.is_empty() {
                            "netease".to_string()
                        } else {
                            p.source_id
                        },
                        if doc_empty {
                            "歌词内容为空".to_string()
                        } else {
                            String::new()
                        },
                    )
                }
                None => {
                    let _ = crate::ncm_enhance::ncm_report_lyric(sid.clone(), "fallback_fail".into());
                    crate::logbuf::warn(&format!(
                        "歌词为空：{title} - {artist}（网易云增强原生失败，回落网易云在线源也无结果）"
                    ));
                    (
                        None,
                        String::new(),
                        String::new(),
                        format!("没有找到《{title}》的歌词"),
                    )
                }
            };
            let _ = tx.send(Msg::Fetch {
                token,
                key,
                raw,
                source,
                source_id,
                notice,
            });
        });
        self.publish();
    }

    fn maybe_load(&mut self, np: &NowPlaying, now: Instant, retry_due: bool, force: bool) {
        let key = self.track_key.clone();
        if key.is_empty() {
            return;
        }
        let clean = self.cfg.title_clean.map(|b| b as u8).unwrap_or(2);
        let (pick, _query, qsig) = self.active_choice(&key);
        let sig = format!(
            "{}|clean={}|ncm={}|pick={}|q={}",
            source_sig(&self.cfg.sources),
            clean,
            if self.ncm_active { 1 } else { 0 },
            pick,
            qsig
        );
        let same_req = key == self.loaded_key && sig == self.loaded_sig;
        if same_req && self.fetching {
            return;
        }
        if same_req && !retry_due && !force {
            return;
        }
        let soft = key == self.track_key && !self.loading && (self.doc.is_some() || self.raw.is_some());
        if !same_req {
            self.fail_count = 0;
            self.retry_at = None;
            self.ncm_retry_at = None;
        }
        self.loaded_sig = sig;
        self.loaded_key = key.clone();
        // 每次真正发起新请求都换 token：旧请求晚回来直接丢弃（换源/换候选/重试）
        self.token += 1;
        if !soft {
            self.loading = true;
        }
        self.retry_at = None;
        self.ncm_retry_at = None;
        if !self.ncm_active {
            self.ncm_wait_at = None;
        }
        self.publish();

        if self.ncm_active {
            let info = crate::ncm_enhance::ncm_lyric_info();
            if info.active {
                match info.status.as_str() {
                    "ready" if !info.lrc.trim().is_empty() || !info.yrc.trim().is_empty() => {
                        let raw = RawLyric {
                            lrc: info.lrc,
                            trans: info.trans,
                            yrc: info.yrc,
                        };
                        self.raw = Some(raw.clone());
                        self.doc = build_doc(&raw, self.cfg.offset_ms, true);
                        self.source = "网易云增强".into();
                        self.source_id = "ncm".into();
                        self.notice = if self.doc.is_some() {
                            String::new()
                        } else {
                            "歌词内容为空".into()
                        };
                        self.loading = false;
                        self.fetching = false;
                        self.fail_count = 0;
                        self.retry_at = None;
                        self.ncm_wait_at = None;
                        crate::ncm_enhance::ncm_report_lyric(info.song_id.clone(), "native".into());
                        crate::logbuf::info(&format!(
                            "歌词已装载：{}（网易云增强，{} 行）",
                            np.title,
                            self.doc.as_ref().map(|d| d.lines.len()).unwrap_or(0)
                        ));
                        self.publish();
                        return;
                    }
                    "pure" => {
                        // 纯音乐歌词里常带「纯音乐，请欣赏」这一行：有内容就照样解析并固定显示它
                        let has_text =
                            !info.lrc.trim().is_empty() || !info.yrc.trim().is_empty();
                        if has_text {
                            let raw = RawLyric {
                                lrc: info.lrc,
                                trans: info.trans,
                                yrc: info.yrc,
                            };
                            self.raw = Some(raw.clone());
                            self.doc = build_doc(&raw, self.cfg.offset_ms, true);
                            self.source = "网易云增强".into();
                            self.source_id = "ncm".into();
                            self.notice = if self.doc.is_some() {
                                String::new()
                            } else {
                                "纯音乐，无歌词".into()
                            };
                            crate::logbuf::info(&format!(
                                "歌词已装载：{}（网易云增强·纯音乐，{} 行）",
                                np.title,
                                self.doc.as_ref().map(|d| d.lines.len()).unwrap_or(0)
                            ));
                        } else {
                            self.raw = None;
                            self.doc = None;
                            self.source = "网易云增强".into();
                            self.source_id = "ncm".into();
                            self.notice = "纯音乐，无歌词".into();
                        }
                        self.loading = false;
                        self.fetching = false;
                        self.fail_count = 0;
                        self.retry_at = None;
                        self.ncm_wait_at = None;
                        crate::ncm_enhance::ncm_report_lyric(info.song_id.clone(), "pure".into());
                        self.publish();
                        return;
                    }
                    "loading" => {
                        let started = *self.ncm_wait_at.get_or_insert(now);
                        if now.duration_since(started) >= NCM_NATIVE_WAIT {
                            crate::logbuf::warn(&format!(
                                "原生歌词插件未返回（>{}ms），改由本进程按歌曲 ID 直取：{}",
                                NCM_NATIVE_WAIT.as_millis(),
                                np.title
                            ));
                            self.spawn_ncm_fallback(np, info.song_id.clone(), now);
                            return;
                        }
                        self.notice = "正在获取原生歌词".into();
                        self.loading = false;
                        self.fetching = false;
                        self.fail_count = 0;
                        self.ncm_retry_at = Some(now + Duration::from_millis(700));
                        crate::ncm_enhance::ncm_report_lyric(info.song_id.clone(), "fetching".into());
                        self.publish();
                        return;
                    }
                    "fail" => {
                        self.spawn_ncm_fallback(np, info.song_id.clone(), now);
                        return;
                    }
                    _ => {}
                }
            }
        }
        self.spawn_fetch(np, false, now);
        if soft {
            // soft 重取时保留旧歌词，只更新加载态（不再显示 loading 遮罩）
            self.loading = false;
            self.publish();
        }
    }

    fn handle_fetch(&mut self, msg: Msg) {
        match msg {
            Msg::Fetch {
                token,
                key,
                raw,
                source,
                source_id,
                notice,
            } => {
                if token != self.token {
                    crate::logbuf::warn(&format!(
                        "歌词结果已到达但请求已被更新，丢弃：{key}"
                    ));
                    return;
                }
                self.fetching = false;
                self.loading = false;
                let soft = self.track_key == key && (self.doc.is_some() || self.raw.is_some());
                if let Some(raw) = raw {
                    self.raw = Some(raw.clone());
                    self.doc = build_doc(&raw, self.cfg.offset_ms, self.ncm_active);
                    self.source = source;
                    self.source_id = source_id;
                    self.notice = if self.doc.is_some() {
                        String::new()
                    } else {
                        "歌词内容为空".into()
                    };
                    self.fail_count = 0;
                    self.retry_at = None;
                } else {
                    if !soft {
                        self.raw = None;
                        self.doc = None;
                        self.source.clear();
                        self.source_id.clear();
                    }
                    self.notice = notice;
                    self.fail_count += 1;
                    let delay = self.next_retry_delay();
                    self.retry_at = Some(Instant::now() + delay);
                    crate::logbuf::warn(&format!(
                        "歌词为空：{} - {}（{} 秒后重试）",
                        self.track.title,
                        self.track.artist,
                        delay.as_secs()
                    ));
                }
                self.publish();
            }
            Msg::Cover {
                token,
                key,
                data,
                url,
            } => {
                if token != self.cover_token || key != self.track_key {
                    return;
                }
                self.cover_pending = false;
                if let Some(d) = data {
                    self.cover = CoverState {
                        data_url: url,
                        color: d.color.clone(),
                        key: key.clone(),
                    };
                    self.cover_rgba = Some(d.rgba48);
                    self.cover_tries = 10;
                    self.publish();
                } else if self.cover_tries < 10 {
                    self.cover_tries += 1;
                    self.cover_retry_at = Some(Instant::now() + Duration::from_millis(700));
                }
            }
        }
    }

    fn spawn_cover_fetch(&mut self, now: Instant) {
        let token = self.cover_token;
        let key = self.track_key.clone();
        let tx = self.tx.clone();
        self.cover_pending = true;
        self.cover_retry_at = None;
        let _ = now;
        std::thread::spawn(move || {
            let url = crate::player::now_cover().unwrap_or_default();
            let data = if url.is_empty() {
                None
            } else {
                cover::analyze(&url)
            };
            let _ = tx.send(Msg::Cover {
                token,
                key,
                data,
                url,
            });
        });
    }

    fn drag_cover_if_needed(&mut self, now: Instant) {
        if self.track_key.is_empty() || self.cover_pending || !self.cover.data_url.is_empty() {
            return;
        }
        if self.cover_tries >= 10 {
            return;
        }
        if self.cover_retry_at.map(|t| now >= t).unwrap_or(true) {
            self.spawn_cover_fetch(now);
        }
    }

    fn current_time_sec(&self, now: Instant) -> f64 {
        let mut pos = self.last_pos;
        if self.playing && self.kind != "frozen" {
            pos += now.duration_since(self.last_pos_at).as_secs_f64();
        }
        if self.duration > 0.0 {
            pos = pos.clamp(0.0, self.duration);
        } else {
            pos = pos.max(0.0);
        }
        pos
    }

    fn update_tray(&mut self, now: Instant) {
        let cfg = crate::tray_lyrics::engine_tray_cfg();
        let sg = crate::tray_lyrics::engine_style_gen();
        if sg != self.tray_style_gen {
            self.tray_style_gen = sg;
            self.tray_pushed = None;
        }
        if !crate::tray_lyrics::is_running() && !crate::tray_native::alive() {
            self.tray_pushed = None;
            return;
        }
        let time_ms = self.current_time_sec(now) * 1000.0;
        // 与词板同一迟滞：词板在下一句起点 +150ms 才换句
        let idx = self
            .doc
            .as_ref()
            .map(|d| current_index(&d.lines, time_ms - TRAY_LINE_HYST_MS))
            .unwrap_or(-1);
        // 固定占位行（纯音乐请欣赏）不按「唱了很久」变暗
        let pinned = self
            .doc
            .as_ref()
            .and_then(|d| d.lines.get(idx.max(0) as usize).map(|l| l.end >= PIN_END_MS * 0.5))
            .unwrap_or(false);
        let idle = self
            .doc
            .as_ref()
            .and_then(|d| d.lines.get(idx.max(0) as usize).map(|l| time_ms - l.start > 12000.0))
            .unwrap_or(false)
            && idx >= 0
            && !pinned;
        let line_text = if idx >= 0 {
            self.doc
                .as_ref()
                .and_then(|d| d.lines.get(idx as usize))
                .map(|l| l.text.trim().to_string())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let text = if cfg.show_lyric {
            line_text.clone()
        } else {
            String::new()
        };
        let title = if cfg.show_lyric && line_text.is_empty() && cfg.no_lyric == "title" {
            self.track.title.clone()
        } else if cfg.show_title {
            self.track.title.clone()
        } else {
            String::new()
        };
        let artist = if cfg.show_lyric && line_text.is_empty() && cfg.no_lyric == "title" {
            String::new()
        } else if cfg.show_artist {
            self.track.artist.clone()
        } else {
            String::new()
        };
        let second = if !cfg.show_lyric || cfg.lines != "double" {
            String::new()
        } else if let Some(d) = self.doc.as_ref().filter(|_| idx >= 0) {
            let i = idx as usize;
            let cur = &d.lines[i];
            if cfg.trans_second && cur.trans.as_deref().map(|t| !t.trim().is_empty()).unwrap_or(false) {
                cur.trans.as_deref().unwrap_or("").trim().to_string()
            } else {
                let mine = cur.text.trim();
                let mut found = String::new();
                for k in (i + 1)..d.lines.len().min(i + 7) {
                    let t = d.lines[k].text.trim();
                    if t.is_empty() || t == mine {
                        continue;
                    }
                    found = t.to_string();
                    break;
                }
                found
            }
        } else {
            String::new()
        };
        let base = if cfg.color_mode == "cover" && !self.cover.color.is_empty() {
            cover::lift_color(&self.cover.color)
        } else {
            cover::parse_hex_rgb(&cfg.color).unwrap_or([255, 255, 255])
        };
        let alpha = if idle { 0x6bu8 } else { 0xffu8 };
        let color = format!("#{alpha:02x}{:02x}{:02x}{:02x}", base[0], base[1], base[2]);
        let track_label = format!("{}\u{2}{}", self.track.title, self.track.artist);
        let mut h: u32 = 0x811c9dc5;
        for u in format!("{track_label}\u{1}{idx}").encode_utf16() {
            h ^= u as u32;
            h = h.wrapping_mul(0x01000193);
        }
        let key = h as u64;
        let playing = self.playing;
        let cover_wanted = cfg.cover && !self.cover.data_url.is_empty() && self.cover_rgba.is_some();
        let cover_key = if cover_wanted { self.track_key.clone() } else { String::new() };
        let changed = match &self.tray_pushed {
            Some(p) => {
                p.text != text
                    || p.key != key
                    || p.color != color
                    || p.second != second
                    || p.title != title
                    || p.artist != artist
                    || p.playing != playing
                    || p.cover_key != cover_key
            }
            None => true,
        };
        if !changed {
            return;
        }
        self.tray_pushed = Some(TrayPushed {
            text: text.clone(),
            key,
            color: color.clone(),
            second: second.clone(),
            title: title.clone(),
            artist: artist.clone(),
            playing,
            cover_key: cover_key.clone(),
        });
        crate::tray_lyrics::engine_set_line(
            &self.app,
            text,
            key,
            color,
            second,
            title,
            artist,
            playing,
        );
        if cover_wanted {
            if let Some(px) = &self.cover_rgba {
                crate::tray_lyrics::engine_set_cover(48, 48, px.clone());
            }
        } else {
            crate::tray_lyrics::engine_set_cover(0, 0, Vec::new());
        }
    }

    fn rebuild_doc_for_offset(&mut self) {
        if let Some(raw) = self.raw.clone() {
            let new_doc = build_doc(&raw, self.cfg.offset_ms, self.ncm_active);
            if new_doc != self.doc {
                self.doc = new_doc;
                self.publish();
            }
        }
    }

    fn tick(&mut self, now: Instant) {
        // 配置变化
        let gen = CFG_GEN.load(Ordering::SeqCst);
        if gen != self.cfg_gen {
            self.cfg_gen = gen;
            self.cfg = current_cfg();
            if self.cfg.offset_ms != self.offset_applied {
                self.offset_applied = self.cfg.offset_ms;
                self.rebuild_doc_for_offset();
            }
        }
        let rgen = RELOAD_GEN.load(Ordering::SeqCst);
        let force_reload = rgen != self.reload_gen;
        if force_reload {
            self.reload_gen = rgen;
        }

        let np = crate::player::now_playing();
        let has_track = np.is_some();
        if has_track != self.has_track {
            self.has_track = has_track;
            crate::window::note_track_presence(&self.app, has_track);
        }
        match np {
            Some(np) => {
                let new_key = track_key_of(&np);
                if new_key != self.track_key {
                    self.switch_track(&np, now);
                    let np2 = np.clone();
                    self.last_pos = np.position;
                    self.last_pos_at = now;
                    self.playing = np.playing;
                    self.kind = np.kind.clone();
                    self.duration = np.duration;
                    self.maybe_load(&np2, now, false, false);
                } else {
                    if (np.position - self.last_pos).abs() > 0.0005 {
                        self.last_pos = np.position;
                        self.last_pos_at = now;
                    }
                    if np.title != self.track.title || np.artist != self.track.artist || np.album != self.track.album || np.app != self.track.app {
                        self.track.title = np.title.clone();
                        self.track.artist = np.artist.clone();
                        self.track.album = np.album.clone();
                        self.track.app = np.app.clone();
                    }
                    self.track.duration = np.duration;
                    self.playing = np.playing;
                    self.kind = np.kind.clone();
                    self.duration = np.duration;
                    if self.ncm_active != np.ncm_active {
                        self.ncm_active = np.ncm_active;
                        self.publish();
                    }
                    let retry_due = self.retry_at.map(|t| now >= t).unwrap_or(false)
                        || self.ncm_retry_at.map(|t| now >= t).unwrap_or(false);
                    self.maybe_load(&np, now, retry_due, force_reload);
                }
                self.drag_cover_if_needed(now);
                crate::tray_lyrics::engine_wake(&self.app);
            }
            None => {
                let had = !self.track_key.is_empty();
                if had {
                    self.clear_track_state();
                    self.notice = "暂无播放中的媒体".into();
                    self.publish();
                }
            }
        }
        // 处理 worker 结果
        while let Ok(msg) = self.rx.try_recv() {
            self.handle_fetch(msg);
        }
        self.update_tray(now);
    }
}

pub fn spawn(app: AppHandle) {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut st = Eng {
            app: app.clone(),
            cfg: current_cfg(),
            cfg_gen: CFG_GEN.load(Ordering::SeqCst),
            reload_gen: RELOAD_GEN.load(Ordering::SeqCst),
            offset_applied: current_cfg().offset_ms,
            token: 0,
            cover_token: 0,
            track_key: String::new(),
            track: TrackState::default(),
            has_track: false,
            raw: None,
            doc: None,
            source: String::new(),
            source_id: String::new(),
            notice: String::new(),
            loading: false,
            ncm_active: false,
            loaded_key: String::new(),
            loaded_sig: String::new(),
            fetching: false,
            fail_count: 0,
            retry_at: None,
            ncm_retry_at: None,
            ncm_wait_at: None,
            last_pos: 0.0,
            last_pos_at: Instant::now(),
            playing: false,
            kind: String::new(),
            duration: 0.0,
            cover: CoverState::default(),
            cover_pending: false,
            cover_tries: 0,
            cover_retry_at: None,
            cover_rgba: None,
            tray_pushed: None,
            tray_style_gen: 0,
            tx,
            rx,
        };
        // 初始快照推一次，前端挂载后能拿到空态
        st.publish();
        loop {
            let now = Instant::now();
            st.tick(now);
            std::thread::sleep(Duration::from_millis(50));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_build_yrc_fallback_and_offset() {
        let raw = RawLyric {
            lrc: "[00:01.00]A\n[00:03.00]B\n[00:05.00]C".into(),
            trans: String::new(),
            yrc: "[1000,1000](1000,500,0)A".into(),
        };
        let doc = build_doc(&raw, 0.0, false).unwrap();
        // yrc 行数 < lrc 80% → 回落到 LRC
        assert_eq!(doc.lines.len(), 3);
        assert!(doc.lines[0].words.as_ref().map(|w| !w.is_empty()).unwrap_or(false));
        let doc2 = build_doc(&raw, 500.0, false).unwrap();
        assert_eq!(doc2.lines[0].start, 1500.0);
    }

    #[test]
    fn doc_build_translation() {
        let raw = RawLyric {
            lrc: "[00:01.00]Hello\n[00:03.00]World".into(),
            trans: "[00:01.00]你好\n[00:03.00]世界".into(),
            yrc: String::new(),
        };
        let doc = build_doc(&raw, 0.0, false).unwrap();
        assert_eq!(doc.lines[0].trans.as_deref(), Some("你好"));
    }
}
