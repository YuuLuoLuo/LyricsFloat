//! 自定义在线词源（实验性）。
//!
//! 用户自己填 URL 模板 + JSON 路径，把任意返回 JSON 的歌词接口接进来：
//! 一次搜索拿候选（可带 id / 歌名 / 歌手 / 时长），再按候选 id 取歌词正文。
//!
//! 边界：只发 http/https GET；不接受 Cookie 请求头；超时 8 秒、响应上限 2MB、
//! 候选最多 20 条；不执行任何脚本/模板表达式，路径语法只有 `a.b[0].c`。

use crate::lyrics::{encode, sanitize, unified_score, MIN_SCORE, UA};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use std::time::{Duration, Instant};

/// 单次请求超时（秒）
const TIMEOUT_SECS: u64 = 8;
/// 响应体上限
const MAX_BYTES: usize = 2 * 1024 * 1024;
/// 每个自定义源最多保留的候选数
const MAX_CANDIDATES: usize = 20;
/// 搜索响应最多解析这么多条（防止异常接口返回巨大数组）
const MAX_RAW_ITEMS: usize = 200;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CustomHeader {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
}

/// 自定义源配置。字段名按前端 camelCase 传过来。
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomConfig {
    pub search_url: String,
    pub search_headers: Vec<CustomHeader>,
    pub list_path: String,
    pub id_path: String,
    pub title_path: String,
    pub artist_path: String,
    pub duration_path: String,
    pub duration_unit: String,
    pub lyric_url: String,
    pub lyric_path: String,
    pub lyric_encoding: String,
    pub lyric_decode: String,
    pub unescape: bool,
}

/// 带阶段信息的失败：测试弹窗要告诉用户是哪一步出的问题。
#[derive(Debug, Clone)]
pub struct StageErr {
    pub stage: &'static str,
    pub message: String,
}

impl StageErr {
    fn new(stage: &'static str, message: impl Into<String>) -> Self {
        StageErr {
            stage,
            message: message.into(),
        }
    }
}

/// 一条解析出来的候选（还没包成 LyricCandidate）。
#[derive(Clone, Debug)]
pub struct Hit {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub duration: f64,
    pub score: f64,
}

pub struct SearchOut {
    pub url: String,
    pub total: usize,
    pub hits: Vec<Hit>,
}

fn check_url(url: &str) -> Result<(), StageErr> {
    let low = url.trim().to_ascii_lowercase();
    if low.starts_with("http://") || low.starts_with("https://") {
        Ok(())
    } else {
        Err(StageErr::new("url", "地址必须以 http:// 或 https:// 开头"))
    }
}

/// 把 `{q}` / `{artist}` / `{duration}` / `{id}` 换掉。值由调用方先编码好。
fn render_url(tpl: &str, pairs: &[(&str, String)]) -> String {
    let mut out = tpl.trim().to_string();
    for (k, v) in pairs {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

/// JSON 路径取值：`a.b[0].c`，空路径 = 整个文档。
pub fn json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let path = path.trim();
    if path.is_empty() {
        return Some(root);
    }
    let mut cur = root;
    for seg in path.split('.') {
        if seg.is_empty() {
            continue;
        }
        let name_end = seg.find('[').unwrap_or(seg.len());
        let name = &seg[..name_end];
        if !name.is_empty() {
            cur = cur.get(name)?;
        }
        let mut rest = &seg[name_end..];
        while !rest.is_empty() {
            if !rest.starts_with('[') {
                return None;
            }
            let end = rest.find(']')?;
            let idx: usize = rest[1..end].trim().parse().ok()?;
            cur = cur.get(idx)?;
            rest = &rest[end + 1..];
        }
    }
    Some(cur)
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// 响应解码：先按 UTF-8，非法字节再按 GBK。
fn decode_auto(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    #[cfg(windows)]
    if let Some(s) = crate::lyrics::gbk_to_string(bytes) {
        return s;
    }
    String::from_utf8_lossy(bytes).to_string()
}

/// 按配置的解码方式（utf-8 / gbk）解字节。
fn decode_with(bytes: &[u8], encoding: &str) -> String {
    if encoding.eq_ignore_ascii_case("gbk") {
        #[cfg(windows)]
        if let Some(s) = crate::lyrics::gbk_to_string(bytes) {
            return s;
        }
        return String::from_utf8_lossy(bytes).to_string();
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => String::from_utf8_lossy(bytes).to_string(),
    }
}

/// 发一次受限 GET：带用户请求头（禁止 Cookie / 去掉换行）、超时 8 秒、响应 ≤ 2MB。
fn fetch(url: &str, headers: &[CustomHeader], stage: &'static str) -> Result<Vec<u8>, StageErr> {
    check_url(url).map_err(|e| StageErr::new("url", e.message))?;
    let agent = crate::lyrics::build_agent(Duration::from_secs(5), Duration::from_secs(TIMEOUT_SECS));
    let mut req = agent
        .get(url)
        .set("User-Agent", UA)
        .set("Accept", "application/json, text/plain, */*")
        .set("Accept-Language", "zh-CN,zh;q=0.9");
    for h in headers {
        let name = h.name.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("cookie") {
            continue;
        }
        let value = h.value.replace(['\r', '\n'], "");
        req = req.set(name, &value);
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => {
            return Err(StageErr::new(stage, format!("HTTP {code}（{url}）")));
        }
        Err(e) => {
            return Err(StageErr::new(stage, format!("请求失败：{e}（{url}）")));
        }
    };
    let code = resp.status();
    if code != 200 {
        return Err(StageErr::new(stage, format!("HTTP {code}（{url}）")));
    }
    let mut buf = Vec::new();
    let mut reader = resp.into_reader().take((MAX_BYTES + 1) as u64);
    reader
        .read_to_end(&mut buf)
        .map_err(|e| StageErr::new(stage, format!("读取响应失败：{e}")))?;
    if buf.len() > MAX_BYTES {
        return Err(StageErr::new(
            stage,
            format!("响应超过 {} MB 上限", MAX_BYTES / 1024 / 1024),
        ));
    }
    Ok(buf)
}

// ---------------------------------------------------------------- 解码工具

fn b64_val(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// 标准 / URL-safe Base64 解码（容忍空白、缺省填充与 `data:...;base64,` 前缀）。
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let trimmed = s.trim();
    let body = match trimmed.split_once("base64,") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    let mut seen = 0usize;
    for b in body.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let v = b64_val(b)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        seen += 1;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    if seen == 0 {
        return None;
    }
    Some(out)
}

fn decode_entity(ent: &str) -> Option<String> {
    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
        return u32::from_str_radix(hex, 16)
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string());
    }
    if let Some(dec) = ent.strip_prefix('#') {
        return dec
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string());
    }
    match ent {
        "amp" => Some("&".into()),
        "lt" => Some("<".into()),
        "gt" => Some(">".into()),
        "quot" => Some("\"".into()),
        "apos" => Some("'".into()),
        "nbsp" => Some(" ".into()),
        _ => None,
    }
}

fn html_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < s.len() {
        if bytes[i] == b'&' {
            if let Some(rel) = s[i..].find(';') {
                if rel > 1 && rel <= 10 {
                    if let Some(rep) = decode_entity(&s[i + 1..i + rel]) {
                        out.push_str(&rep);
                        i += rel + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 反转义：`\n \r \t \\ \" \' \/ \uXXXX`（含代理对）+ 常见 HTML 实体。
pub fn unescape_text(s: &str) -> String {
    let mut stage1 = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            match chars[i + 1] {
                'n' => {
                    stage1.push('\n');
                    i += 2;
                    continue;
                }
                'r' => {
                    stage1.push('\r');
                    i += 2;
                    continue;
                }
                't' => {
                    stage1.push('\t');
                    i += 2;
                    continue;
                }
                '\\' => {
                    stage1.push('\\');
                    i += 2;
                    continue;
                }
                '"' => {
                    stage1.push('"');
                    i += 2;
                    continue;
                }
                '\'' => {
                    stage1.push('\'');
                    i += 2;
                    continue;
                }
                '/' => {
                    stage1.push('/');
                    i += 2;
                    continue;
                }
                'u' if i + 5 < chars.len() => {
                    let hex: String = chars[i + 2..i + 6].iter().collect();
                    if let Ok(cp) = u32::from_str_radix(&hex, 16) {
                        // 代理对：\uD83D\uDE00
                        if (0xD800..=0xDBFF).contains(&cp)
                            && i + 11 < chars.len()
                            && chars[i + 6] == '\\'
                            && chars[i + 7] == 'u'
                        {
                            let hex2: String = chars[i + 8..i + 12].iter().collect();
                            if let Ok(lo) = u32::from_str_radix(&hex2, 16) {
                                if (0xDC00..=0xDFFF).contains(&lo) {
                                    let full = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                    if let Some(ch) = char::from_u32(full) {
                                        stage1.push(ch);
                                        i += 12;
                                        continue;
                                    }
                                }
                            }
                        }
                        if let Some(ch) = char::from_u32(cp) {
                            stage1.push(ch);
                            i += 6;
                            continue;
                        }
                    }
                }
                _ => {}
            }
        }
        stage1.push(c);
        i += 1;
    }
    html_unescape(&stage1)
}

// ---------------------------------------------------------------- 搜索 / 取词

/// 搜一次：返回拼接好的请求地址、原始数组长度与按分数降序排好的候选。
pub fn search(
    cfg: &CustomConfig,
    title: &str,
    artist: &str,
    duration: f64,
) -> Result<SearchOut, StageErr> {
    if cfg.search_url.trim().is_empty() {
        return Err(StageErr::new("url", "还没有填搜索 URL"));
    }
    let dur_s = if duration >= 1.0 {
        format!("{}", duration.round() as i64)
    } else {
        String::new()
    };
    let url = render_url(
        &cfg.search_url,
        &[
            ("q", encode(title)),
            ("artist", encode(artist)),
            ("duration", dur_s),
        ],
    );
    let bytes = fetch(&url, &cfg.search_headers, "http")?;
    let text = decode_auto(&bytes);
    let root: Value = serde_json::from_str(&text)
        .map_err(|e| StageErr::new("json", format!("搜索响应不是合法 JSON：{e}")))?;
    let list_val = json_path(&root, &cfg.list_path).ok_or_else(|| {
        StageErr::new(
            "list",
            format!(
                "listPath 取不到内容（{}）",
                if cfg.list_path.trim().is_empty() {
                    "顶层"
                } else {
                    cfg.list_path.trim()
                }
            ),
        )
    })?;
    let arr = list_val
        .as_array()
        .ok_or_else(|| StageErr::new("list", "listPath 指向的不是数组"))?;

    // durationUnit 默认按毫秒（网易云/QQ 这类国内接口的主流）；只有明确写 s 才当秒
    let unit_ms = !cfg.duration_unit.eq_ignore_ascii_case("s");
    let mut hits: Vec<Hit> = Vec::new();
    for item in arr.iter().take(MAX_RAW_ITEMS) {
        let get = |p: &str| -> String {
            let p = p.trim();
            if p.is_empty() {
                return String::new();
            }
            json_path(item, p).map(value_text).unwrap_or_default()
        };
        let id = get(&cfg.id_path).trim().to_string();
        let ct = get(&cfg.title_path).trim().to_string();
        let ca = get(&cfg.artist_path).trim().to_string();
        let rd = get(&cfg.duration_path);
        let mut dur = rd.trim().parse::<f64>().unwrap_or(0.0);
        if !dur.is_finite() || dur < 0.0 {
            dur = 0.0;
        }
        if unit_ms {
            dur /= 1000.0;
        }
        if ct.is_empty() && ca.is_empty() && id.is_empty() {
            continue;
        }
        let score = unified_score(title, artist, duration, &ct, &ca, dur, true);
        hits.push(Hit {
            id,
            title: ct,
            artist: ca,
            duration: dur,
            score,
        });
    }
    let total = hits.len();
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    hits.truncate(MAX_CANDIDATES);
    Ok(SearchOut { url, total, hits })
}

/// 取一条候选的歌词：请求 lyricUrl → 路径取值 → base64/编码/反转义 → sanitize。
/// 返回 (清洗后的 LRC, 实际请求的歌词 URL)。
pub fn lyric_for(cfg: &CustomConfig, id: &str) -> Result<(String, String), StageErr> {
    if cfg.lyric_url.trim().is_empty() {
        return Err(StageErr::new("url", "还没有填歌词 URL"));
    }
    let url = render_url(&cfg.lyric_url, &[("id", encode(id))]);
    let bytes = fetch(&url, &cfg.search_headers, "lyric-http")?;
    let text = decode_with(&bytes, &cfg.lyric_encoding);
    let raw = if cfg.lyric_path.trim().is_empty() {
        text
    } else {
        let root: Value = serde_json::from_str(&text).map_err(|e| {
            StageErr::new(
                "lyric-json",
                format!("歌词响应不是合法 JSON（{e}）；如果接口直接返回歌词文本，把 lyricPath 留空"),
            )
        })?;
        let v = json_path(&root, &cfg.lyric_path).ok_or_else(|| {
            StageErr::new(
                "lyric-path",
                format!("lyricPath 取不到内容（{}）", cfg.lyric_path.trim()),
            )
        })?;
        value_text(v)
    };
    let raw = if cfg.lyric_decode.eq_ignore_ascii_case("base64") {
        let dec = base64_decode(&raw)
            .ok_or_else(|| StageErr::new("base64", "Base64 解码失败：内容不是合法的 Base64"))?;
        decode_with(&dec, &cfg.lyric_encoding)
    } else {
        raw
    };
    let raw = if cfg.unescape {
        unescape_text(&raw)
    } else {
        raw
    };
    let lrc = sanitize(&raw)
        .ok_or_else(|| StageErr::new("content", "提取到的歌词没有有效时间轴行（至少需要 2 行带时间码）"))?;
    Ok((lrc, url))
}

// ---------------------------------------------------------------- 测试命令

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestCandidate {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub duration: f64,
    pub score: f64,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    pub ok: bool,
    pub stage: String,
    pub message: String,
    pub search_url: String,
    pub lyric_url: String,
    pub total: usize,
    pub candidates: Vec<TestCandidate>,
    pub used_title: String,
    pub used_artist: String,
    pub lines: usize,
    pub preview: Vec<String>,
}

fn run_test(
    cfg: &CustomConfig,
    title: &str,
    artist: &str,
    duration: f64,
) -> TestResult {
    let t0 = Instant::now();
    let mut out = TestResult::default();
    let title = title.trim();
    let artist = artist.trim();
    if title.is_empty() {
        out.stage = "input".into();
        out.message = "先填一个示例歌名".into();
        return out;
    }
    let searched = match search(cfg, title, artist, duration) {
        Ok(s) => s,
        Err(e) => {
            out.stage = e.stage.into();
            out.message = e.message;
            // 搜索失败时也把拼好的 URL 留给用户看
            if out.search_url.is_empty() {
                out.search_url = render_url(
                    &cfg.search_url,
                    &[
                        ("q", encode(title)),
                        ("artist", encode(artist)),
                        (
                            "duration",
                            if duration >= 1.0 {
                                format!("{}", duration.round() as i64)
                            } else {
                                String::new()
                            },
                        ),
                    ],
                );
            }
            return out;
        }
    };
    out.search_url = searched.url;
    out.total = searched.total;
    out.candidates = searched
        .hits
        .iter()
        .map(|h| TestCandidate {
            id: h.id.clone(),
            title: h.title.clone(),
            artist: h.artist.clone(),
            duration: h.duration,
            score: h.score,
        })
        .collect();
    if searched.hits.is_empty() {
        out.stage = "empty".into();
        out.message = "搜索成功，但 listPath 下没有可用候选（检查路径和取值字段）".into();
        return out;
    }
    // 优先拿能过有效阈值的最高分；都不过阈值时也拿第一条，方便先把歌词那半边测通
    let (best, weak) = match searched.hits.iter().find(|h| h.score >= MIN_SCORE) {
        Some(h) => (h, false),
        None => (&searched.hits[0], true),
    };
    out.used_title = best.title.clone();
    out.used_artist = best.artist.clone();
    out.lyric_url = render_url(&cfg.lyric_url, &[("id", encode(&best.id))]);
    match lyric_for(cfg, &best.id) {
        Ok((lrc, url)) => {
            out.lyric_url = url;
            let lines: Vec<&str> = lrc.lines().collect();
            out.lines = lines.len();
            out.preview = lines.iter().take(10).map(|s| s.to_string()).collect();
            out.ok = true;
            out.stage = "ok".into();
            out.message = if weak {
                format!(
                    "歌词取到了，但最高分只有 {:.0}（低于有效阈值 {:.0}），正式匹配时可能不会被选用；检查歌名/歌手路径是否正确",
                    best.score, MIN_SCORE
                )
            } else {
                format!("测试通过，耗时 {}ms", t0.elapsed().as_millis())
            };
        }
        Err(e) => {
            out.stage = e.stage.into();
            out.message = e.message;
        }
    }
    out
}

/// 导出自定义词源：弹「另存为」，把前端拼好的 JSON 写出去。返回写出的路径，取消返回空串。
/// `file` 是建议的默认文件名（前端按词源名生成，已去掉非法字符）。
#[tauri::command]
pub fn custom_sources_export(json: String, file: String) -> String {
    let default_name = if file.trim().is_empty() {
        "LyricsFloat自定义词源.json".to_string()
    } else {
        file.trim().to_string()
    };
    let Some(path) = crate::settings_io::pick_save_path("导出自定义词源", &default_name) else {
        return String::new();
    };
    match std::fs::write(&path, json) {
        Ok(()) => {
            crate::logbuf::info(&format!("自定义词源已导出：{}", path.display()));
            path.to_string_lossy().to_string()
        }
        Err(e) => {
            crate::logbuf::error(&format!("导出自定义词源失败：{e}"));
            String::new()
        }
    }
}

/// 选一个要导入的自定义词源 json 文件，返回路径（取消返回 None）。
#[tauri::command]
pub fn custom_sources_pick_import() -> Option<String> {
    crate::settings_io::pick_open_path("导入自定义词源")
}

#[tauri::command]
pub async fn custom_source_test(
    name: String,
    config: CustomConfig,
    title: String,
    artist: String,
    duration: f64,
) -> TestResult {
    let label = if name.trim().is_empty() {
        "自定义".to_string()
    } else {
        name.trim().to_string()
    };
    let _ = label;
    tauri::async_runtime::spawn_blocking(move || run_test(&config, &title, &artist, duration))
        .await
        .unwrap_or_else(|e| TestResult {
            ok: false,
            stage: "panic".into(),
            message: format!("测试线程异常：{e}"),
            ..Default::default()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_path_handles_objects_arrays_and_missing() {
        let v: Value = serde_json::from_str(
            r#"{"data":{"songs":[{"songmid":"abc","singer":[{"name":"A"}],"interval":240}]}}"#,
        )
        .unwrap();
        assert_eq!(
            json_path(&v, "data.songs[0].songmid")
                .and_then(|x| x.as_str()),
            Some("abc")
        );
        assert_eq!(
            json_path(&v, "data.songs[0].singer[0].name")
                .and_then(|x| x.as_str()),
            Some("A")
        );
        assert!(json_path(&v, "data.songs[3].songmid").is_none());
        assert!(json_path(&v, "data.nope").is_none());
        // 空路径返回根
        assert!(json_path(&v, "").is_some());
        // 顶层数组
        let arr: Value = serde_json::from_str(r#"[{"id":1}]"#).unwrap();
        assert_eq!(json_path(&arr, "[0].id").and_then(|x| x.as_i64()), Some(1));
    }

    #[test]
    fn render_url_encodes_and_leaves_unknown_placeholders() {
        let u = render_url(
            "https://x/api?q={q}&a={artist}&t={duration}&x={other}",
            &[
                ("q", encode("晴天 周杰伦")),
                ("artist", encode("周杰伦")),
                ("duration", "269".into()),
            ],
        );
        assert!(u.contains("q=%E6%99%B4%E5%A4%A9%20%E5%91%A8%E6%9D%B0%E4%BC%A6"));
        assert!(u.contains("t=269"));
        assert!(u.contains("x={other}"));
    }

    #[test]
    fn base64_decodes_standard_and_urlsafe() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        // 含 + / 的字节
        assert_eq!(base64_decode("++//").unwrap(), vec![0xFB, 0xEF, 0xFF]);
        assert_eq!(base64_decode("--__").unwrap(), vec![0xFB, 0xEF, 0xFF]);
        // data URL 前缀
        assert_eq!(base64_decode("data:text/plain;base64,aGk=").unwrap(), b"hi");
        assert!(base64_decode("").is_none());
        assert!(base64_decode("!!!!").is_none());
    }

    #[test]
    fn unescape_handles_backslashes_unicode_and_entities() {
        assert_eq!(unescape_text("[00:01.00]a\\nb"), "[00:01.00]a\nb");
        assert_eq!(unescape_text("\\u6674\\u5929"), "晴天");
        assert_eq!(unescape_text("\\uD83D\\uDE00"), "😀");
        assert_eq!(unescape_text("A &amp; B &#x6674; &#22825; &quot;x&quot;"), "A & B 晴 天 \"x\"");
    }

    #[test]
    fn config_deserializes_from_camel_case_and_defaults() {
        let cfg: CustomConfig = serde_json::from_str(
            r#"{"searchUrl":"https://a/s?q={q}","lyricUrl":"https://a/l?id={id}","durationUnit":"s","unescape":true}"#,
        )
        .unwrap();
        assert_eq!(cfg.search_url, "https://a/s?q={q}");
        assert_eq!(cfg.duration_unit, "s");
        assert!(cfg.unescape);
        assert!(cfg.search_headers.is_empty());
        assert_eq!(cfg.lyric_decode, "");
    }

    fn b64_encode(bytes: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            out.push(T[((n >> 18) & 63) as usize] as char);
            out.push(T[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
            out.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
        }
        out
    }

    /// 起一个本地桩 HTTP 服务，跑通「搜索 → 取歌词 → 测试命令」全流程。
    /// 歌词走 base64 + JSON 路径，同时覆盖解码链路。
    #[test]
    fn full_flow_against_local_stub() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let srv = std::thread::spawn(move || {
            while !st.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_nonblocking(false);
                        let mut buf = [0u8; 4096];
                        let n = sock.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .unwrap_or("")
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .to_string();
                        let body = if path.starts_with("/search") {
                            r#"{"data":[{"id":"42","name":"晴天","artist":"周杰伦","dur":269000},{"id":"43","name":"晴天 (Live)","artist":"周杰伦","dur":270000}]}"#.to_string()
                        } else if path.starts_with("/lyric") {
                            let lrc = "[00:01.00]故事的小黄花\n[00:02.50]从出生那年就飘着\n[00:04.00]吹着前奏望着天空";
                            format!(r#"{{"lrc":"{}"}}"#, b64_encode(lrc.as_bytes()))
                        } else {
                            String::new()
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let cfg = CustomConfig {
            search_url: format!("http://127.0.0.1:{port}/search?q={{q}}&artist={{artist}}"),
            search_headers: vec![CustomHeader {
                name: "Referer".into(),
                value: "http://127.0.0.1/".into(),
            }],
            list_path: "data".into(),
            id_path: "id".into(),
            title_path: "name".into(),
            artist_path: "artist".into(),
            duration_path: "dur".into(),
            duration_unit: "ms".into(),
            lyric_url: format!("http://127.0.0.1:{port}/lyric?id={{id}}"),
            lyric_path: "lrc".into(),
            lyric_encoding: "utf-8".into(),
            lyric_decode: "base64".into(),
            unescape: false,
        };

        let got = search(&cfg, "晴天", "周杰伦", 269.0).expect("搜索失败");
        assert_eq!(got.total, 2);
        assert_eq!(got.hits[0].id, "42");
        assert!(got.hits[0].score >= 100.0, "score={}", got.hits[0].score);

        let (lrc, url) = lyric_for(&cfg, "42").expect("取歌词失败");
        assert!(url.ends_with("id=42"));
        assert_eq!(lrc.lines().count(), 3);

        let t = run_test(&cfg, "晴天", "周杰伦", 269.0);
        assert!(t.ok, "测试没通过：{}（{}）", t.message, t.stage);
        assert_eq!(t.lines, 3);
        assert_eq!(t.preview.len(), 3);
        assert_eq!(t.used_title, "晴天");

        // 路径写错时能报出具体阶段
        let mut bad = cfg.clone();
        bad.list_path = "nope".into();
        let t2 = run_test(&bad, "晴天", "周杰伦", 269.0);
        assert!(!t2.ok);
        assert_eq!(t2.stage, "list", "{}", t2.message);

        // 地址非法
        let mut bad2 = cfg.clone();
        bad2.search_url = "ftp://x/?q={q}".into();
        let t3 = run_test(&bad2, "晴天", "周杰伦", 269.0);
        assert!(!t3.ok);
        assert_eq!(t3.stage, "url");

        stop.store(true, Ordering::Relaxed);
        let _ = srv.join();
    }

    /// 用一个假接口的纯函数部分验证：搜索解析分值 + 取词流程（不联网的部分）
    #[test]
    fn search_parses_payload_with_paths() {
        // 直接测 search 的解析逻辑需要 HTTP；这里用同样的取值方式模拟一遍
        let payload: Value = serde_json::from_str(
            r#"{"result":{"list":[
                {"id":11,"name":"晴天","artist":"周杰伦","dt":269000},
                {"id":22,"name":"晴天 (Live)","artist":"周杰伦","dt":270000}
            ]}}"#,
        )
        .unwrap();
        let arr = json_path(&payload, "result.list").unwrap().as_array().unwrap();
        assert_eq!(arr.len(), 2);
        let item = &arr[0];
        assert_eq!(json_path(item, "id").map(value_text).as_deref(), Some("11"));
        assert_eq!(json_path(item, "name").map(value_text).as_deref(), Some("晴天"));
        let dur = json_path(item, "dt")
            .map(value_text)
            .unwrap()
            .parse::<f64>()
            .unwrap()
            / 1000.0;
        assert!((dur - 269.0).abs() < 0.01);
        let score = unified_score("晴天", "周杰伦", 269.0, "晴天", "周杰伦", dur, true);
        assert!(score >= 100.0, "score={score}");
    }
}
