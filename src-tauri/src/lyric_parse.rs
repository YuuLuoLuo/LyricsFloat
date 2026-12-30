//! 歌词解析：LRC / YRC / 翻译合并 / 逐字兜底 / 时间偏移。
//!
//! 逐项对应原前端 `src/core/parser.ts` 的语义（时间一律毫秒，字段名保持与前端
//! `LyricDoc` 一致），供后端歌词引擎直接产出词板 / 任务栏共用的文档。

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct LyricWord {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct LyricLine {
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trans: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<LyricWord>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct LyricMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LyricDoc {
    pub lines: Vec<LyricLine>,
    pub meta: LyricMeta,
    pub has_word_level: bool,
}

/// 行文本归一化：去掉首尾空白，压缩内部空白
fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_meta_tag(line: &str) -> Option<(String, &str)> {
    if !line.starts_with('[') || !line.ends_with(']') {
        return None;
    }
    let inner = &line[1..line.len() - 1];
    let (k, v) = inner.split_once(':')?;
    let k = k.trim().to_ascii_lowercase();
    if matches!(k.as_str(), "ti" | "ar" | "al" | "by" | "offset" | "length") {
        Some((k, v.trim()))
    } else {
        None
    }
}

/// 解析 `[mm:ss(.xx)]` 头，返回 (毫秒, 消费的字节数)
fn parse_time_tag(s: &str) -> Option<(f64, usize)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'[') {
        return None;
    }
    let close = s.find(']')?;
    let inner = &s[1..close];
    let (min_s, rest) = inner.split_once(':')?;
    if min_s.is_empty() || min_s.len() > 3 || !min_s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut sec_s = rest;
    let mut frac_s = "";
    if let Some(pos) = rest.find(|c| c == '.' || c == ':') {
        sec_s = &rest[..pos];
        frac_s = &rest[pos + 1..];
    }
    if sec_s.is_empty() || sec_s.len() > 2 || !sec_s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if !frac_s.is_empty() && (frac_s.len() > 3 || !frac_s.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let min: f64 = min_s.parse().ok()?;
    let sec: f64 = sec_s.parse().ok()?;
    let ms = if frac_s.is_empty() {
        0.0
    } else {
        let padded = format!("{:0<3}", frac_s);
        padded[..3].parse::<f64>().ok()?
    };
    Some((min * 60000.0 + sec * 1000.0 + ms, close + 1))
}

fn fill_ends(lines: &mut [LyricLine], total_duration: Option<f64>) {
    for i in 0..lines.len() {
        let cur_end = lines[i].end;
        if cur_end <= 0.0 || cur_end <= lines[i].start {
            lines[i].end = if i + 1 < lines.len() {
                lines[i + 1].start
            } else {
                let _ = total_duration;
                lines[i].start + 4000.0
            };
        }
    }
    if let (Some(total), Some(last)) = (total_duration, lines.last_mut()) {
        if last.end < last.start {
            last.end = total;
        }
    }
}

/// 解析标准 LRC / 增强 LRC（一行多时间标签、元信息、offset）。
pub fn parse_lrc(raw: &str, total_duration: Option<f64>) -> LyricDoc {
    let mut meta = LyricMeta::default();
    let mut bucket: Vec<LyricLine> = Vec::new();
    let mut offset = 0.0f64;
    let text = raw.trim_start_matches('\u{feff}');

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = parse_meta_tag(line) {
            match k.as_str() {
                "ti" => meta.title = Some(v.to_string()),
                "ar" => meta.artist = Some(v.to_string()),
                "al" => meta.album = Some(v.to_string()),
                "offset" => {
                    offset = v.parse::<f64>().unwrap_or(0.0);
                    if offset != 0.0 {
                        meta.offset = Some(offset);
                    }
                }
                _ => {}
            }
            continue;
        }
        let mut rest = line;
        let mut stamps: Vec<f64> = Vec::new();
        while let Some((ms, used)) = parse_time_tag(rest) {
            stamps.push(ms);
            rest = &rest[used..];
        }
        if stamps.is_empty() {
            continue;
        }
        let content = clean(rest);
        for start in stamps {
            bucket.push(LyricLine {
                start,
                end: 0.0,
                text: content.clone(),
                trans: None,
                words: None,
            });
        }
    }

    bucket.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    let mut lines = if offset != 0.0 {
        bucket
            .into_iter()
            .map(|mut l| {
                l.start = (l.start - offset).max(0.0);
                l.end = (l.end - offset).max(0.0);
                l
            })
            .collect::<Vec<_>>()
    } else {
        bucket
    };
    fill_ends(&mut lines, total_duration);
    LyricDoc {
        lines,
        meta,
        has_word_level: false,
    }
}

/// 解析 YRC（网易云逐字歌词文本形式）。
/// 行：`[行开始ms,行时长ms](词开始ms,词时长ms,0)词...`
pub fn parse_yrc(raw: &str, total_duration: Option<f64>) -> LyricDoc {
    let mut lines: Vec<LyricLine> = Vec::new();
    let mut offset = 0.0f64;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = parse_meta_tag(line) {
            if k == "offset" {
                offset = v.parse::<f64>().unwrap_or(0.0);
            }
            continue;
        }
        let Some(inner) = line.strip_prefix('[') else { continue };
        let Some(close) = inner.find(']') else { continue };
        let head = &inner[..close];
        let body = &inner[close + 1..];
        let Some((s, d)) = head.split_once(',') else { continue };
        let (Ok(line_start), Ok(line_dur)) = (s.trim().parse::<f64>(), d.trim().parse::<f64>()) else {
            continue;
        };
        let mut words: Vec<LyricWord> = Vec::new();
        let mut rest = body;
        while let Some(open) = rest.find('(') {
            rest = &rest[open + 1..];
            let Some(close) = rest.find(')') else { break };
            let head = &rest[..close];
            let mut it = head.split(',');
            let (Some(ws), Some(wd), _) = (it.next(), it.next(), it.next()) else {
                rest = &rest[close + 1..];
                continue;
            };
            let (Ok(start), Ok(dur)) = (ws.trim().parse::<f64>(), wd.trim().parse::<f64>()) else {
                rest = &rest[close + 1..];
                continue;
            };
            rest = &rest[close + 1..];
            let next_open = rest.find('(').unwrap_or(rest.len());
            let txt = &rest[..next_open];
            rest = &rest[next_open..];
            if txt.is_empty() {
                continue;
            }
            words.push(LyricWord {
                start,
                end: start + dur,
                text: txt.to_string(),
            });
        }
        let plain = words.iter().map(|w| w.text.as_str()).collect::<String>();
        lines.push(LyricLine {
            start: line_start,
            end: line_start + line_dur,
            text: clean(&plain),
            trans: None,
            words: if words.is_empty() { None } else { Some(words) },
        });
    }

    lines.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    if offset != 0.0 {
        for l in &mut lines {
            l.start = (l.start - offset).max(0.0);
            l.end = (l.end - offset).max(0.0);
            if let Some(ws) = &mut l.words {
                for w in ws {
                    w.start = (w.start - offset).max(0.0);
                    w.end = (w.end - offset).max(0.0);
                }
            }
        }
    }
    let has_word_level = lines.iter().any(|l| l.words.as_ref().map(|w| !w.is_empty()).unwrap_or(false));
    fill_ends(&mut lines, total_duration);
    LyricDoc {
        lines,
        meta: LyricMeta::default(),
        has_word_level,
    }
}

#[allow(dead_code)]
fn is_yrc_line(line: &str) -> bool {
    let Some(inner) = line.strip_prefix('[') else { return false };
    let Some(close) = inner.find(']') else { return false };
    let head = &inner[..close];
    let Some((a, b)) = head.split_once(',') else { return false };
    !a.is_empty()
        && !b.is_empty()
        && a.bytes().all(|c| c.is_ascii_digit())
        && b.bytes().all(|c| c.is_ascii_digit())
}

/// 自动识别格式
#[allow(dead_code)]
pub fn parse_lyric(raw: &str, total_duration: Option<f64>) -> LyricDoc {
    let first = raw.trim().lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if is_yrc_line(first) {
        parse_yrc(raw, total_duration)
    } else {
        parse_lrc(raw, total_duration)
    }
}

const CJK: fn(char) -> bool = |c| matches!(c as u32, 0x3400..=0x9fff | 0xf900..=0xfaff);
fn is_gap(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '，' | '。'
                | '！'
                | '？'
                | '、'
                | ','
                | '.'
                | '!'
                | '?'
                | '…'
                | '—'
                | '~'
                | '·'
                | '\''
                | '"'
                | '“'
                | '”'
                | '‘'
                | '’'
                | ':'
                | ';'
                | '：'
                | '；'
                | '（'
                | '）'
                | '('
                | ')'
                | '《'
                | '》'
                | '〈'
                | '〉'
                | '「'
                | '」'
                | '【'
                | '】'
        )
}

struct Unit {
    t: String,
    w: f64,
    gap: bool,
}

fn split_units(text: &str) -> Vec<Unit> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let flush = |buf: &mut String, out: &mut Vec<Unit>| {
        if !buf.is_empty() {
            let w = buf.chars().count() as f64 * 0.55;
            out.push(Unit {
                t: std::mem::take(buf),
                w,
                gap: false,
            });
        }
    };
    for ch in text.chars() {
        if CJK(ch) {
            flush(&mut buf, &mut out);
            out.push(Unit {
                t: ch.to_string(),
                w: 1.0,
                gap: false,
            });
        } else if is_gap(ch) {
            flush(&mut buf, &mut out);
            out.push(Unit {
                t: ch.to_string(),
                w: 0.0,
                gap: true,
            });
        } else {
            buf.push(ch);
        }
    }
    flush(&mut buf, &mut out);
    out
}

/// 没有官方逐字时间轴时，按字面宽度把这一行的时长均分下去。
pub fn synthesize_words(doc: LyricDoc) -> LyricDoc {
    let mut out = doc.clone();
    for line in &mut out.lines {
        if line.words.as_ref().map(|w| !w.is_empty()).unwrap_or(false) || line.text.is_empty() {
            continue;
        }
        let span = (line.end - line.start).max(200.0);
        let units = split_units(&line.text);
        let total: f64 = units.iter().filter(|u| !u.gap).map(|u| u.w).sum();
        if total <= 0.0 {
            continue;
        }
        let mut words: Vec<LyricWord> = Vec::new();
        let mut acc = 0.0f64;
        for u in units {
            if u.gap {
                if let Some(last) = words.last_mut() {
                    last.text.push_str(&u.t);
                }
                continue;
            }
            let start = line.start + span * acc / total;
            acc += u.w;
            let end = line.start + span * acc / total;
            words.push(LyricWord {
                start,
                end,
                text: u.t,
            });
        }
        line.words = if words.is_empty() { None } else { Some(words) };
    }
    out
}

/// 合并翻译（按起始时间就近匹配，容差 400ms）。
pub fn merge_translation(mut doc: LyricDoc, trans_raw: &str) -> LyricDoc {
    let trans = parse_lrc(trans_raw, None);
    if trans.lines.is_empty() {
        return doc;
    }
    for line in &mut doc.lines {
        let mut best: Option<(f64, String)> = None;
        for t in &trans.lines {
            if t.text.is_empty() {
                continue;
            }
            let diff = (t.start - line.start).abs();
            if diff <= 0.01 {
                line.trans = Some(t.text.clone());
                best = None;
                break;
            }
            if diff <= 400.0 && best.as_ref().map(|b| diff < b.0).unwrap_or(true) {
                best = Some((diff, t.text.clone()));
            }
        }
        if line.trans.is_none() {
            if let Some((_, text)) = best {
                line.trans = Some(text);
            }
        }
    }
    doc
}

/// 把时间偏移套用到整份文档（毫秒；封顶到 0）。
pub fn apply_offset(mut doc: LyricDoc, offset_ms: f64) -> LyricDoc {
    if offset_ms == 0.0 {
        return doc;
    }
    for l in &mut doc.lines {
        l.start = (l.start + offset_ms).max(0.0);
        l.end = (l.end + offset_ms).max(0.0);
        if let Some(ws) = &mut l.words {
            for w in ws {
                w.start = (w.start + offset_ms).max(0.0);
                w.end = (w.end + offset_ms).max(0.0);
            }
        }
    }
    doc
}

/// 固定占位行（纯音乐 / 请欣赏）的结束时间：足够大，整首歌都在这一句上
pub const PIN_END_MS: f64 = 1.0e15;

/// 是否是「纯音乐，请欣赏」这类没有实际歌词内容的占位行。
pub fn is_placeholder_line(text: &str) -> bool {
    let t: String = text
        .chars()
        .filter(|c| {
            !c.is_whitespace()
                && !"，,。.、!！?？~～…：:；;（）()【】[]《》\"'“”‘’".contains(*c)
        })
        .collect::<String>()
        .to_lowercase();
    if t.is_empty() || t.chars().count() > 24 {
        return false;
    }
    let has = |k: &str| t.contains(k);
    (has("纯音乐") && (has("欣赏") || t.chars().count() <= 12))
        || (has("请欣赏") && !has("歌手"))
        || (has("instrumental") && t.chars().count() <= 24)
        || t == "暂无歌词"
}

/// 占位行的展示规则：
/// - 整份歌词只有一行占位行 → 从 0 到曲末都固定显示这一行；
/// - 多行且最后一行是占位行 → 按时间线走，最后一行播放完后仍固定停在它上面，不再留空。
pub fn pin_placeholder_lines(doc: &mut LyricDoc) {
    let n = doc.lines.len();
    if n == 0 {
        return;
    }
    if n == 1 {
        if is_placeholder_line(&doc.lines[0].text) {
            doc.lines[0].start = 0.0;
            doc.lines[0].end = PIN_END_MS;
        }
        return;
    }
    if is_placeholder_line(&doc.lines[n - 1].text) {
        doc.lines[n - 1].end = PIN_END_MS;
    }
}

pub fn current_index(lines: &[LyricLine], time_ms: f64) -> isize {
    if lines.is_empty() || time_ms < lines[0].start {
        return -1;
    }
    let mut lo = 0usize;
    let mut hi = lines.len() - 1;
    let mut ans = 0usize;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        if lines[mid].start <= time_ms {
            ans = mid;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    ans as isize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_basic_multi_tags_and_offset() {
        let raw = "[ti:Song]\n[ar:Artist]\n[offset:100]\n[00:01.00][00:10.50]Hello\n[00:05.123]World";
        let doc = parse_lrc(raw, None);
        assert_eq!(doc.meta.title.as_deref(), Some("Song"));
        assert_eq!(doc.lines.len(), 3);
        assert_eq!(doc.lines[0].start, 900.0);
        assert_eq!(doc.lines[0].text, "Hello");
        assert_eq!(doc.lines[1].start, 5023.0);
        assert_eq!(doc.lines[1].end, 10400.0);
        assert_eq!(doc.lines[2].start, 10400.0);
    }

    #[test]
    fn yrc_words_and_fallback_to_lrc() {
        let yrc = "[1000,2000](1000,500,0)Hel(1500,500,0)lo (2000,1000,0)world";
        let doc = parse_yrc(yrc, None);
        assert!(doc.has_word_level);
        assert_eq!(doc.lines.len(), 1);
        let l = &doc.lines[0];
        assert_eq!(l.start, 1000.0);
        assert_eq!(l.end, 3000.0);
        assert_eq!(l.text, "Hello world");
        let ws = l.words.as_ref().unwrap();
        assert_eq!(ws.len(), 3);
        assert_eq!(ws[0].text, "Hel");
        assert_eq!(ws[1].start, 1500.0);
    }

    #[test]
    fn translation_merges_by_nearest_time() {
        let doc = parse_lrc("[00:01.00]Hello\n[00:03.00]World", None);
        let merged = merge_translation(doc, "[00:01.05]你好\n[00:03.20]世界");
        assert_eq!(merged.lines[0].trans.as_deref(), Some("你好"));
        assert_eq!(merged.lines[1].trans.as_deref(), Some("世界"));
    }

    #[test]
    fn synthesize_words_splits_cjk_and_english() {
        let doc = parse_lrc("[00:00.00]你好 world!\n[00:04.00]End", None);
        let out = synthesize_words(doc);
        let words = out.lines[0].words.as_ref().unwrap();
        assert_eq!(words[0].text, "你");
        assert_eq!(words[1].text, "好 ");
        assert_eq!(words[0].start, 0.0);
        assert!(words.last().unwrap().text.contains('!'));
    }

    #[test]
    fn offset_and_current_index() {
        let doc = apply_offset(parse_lrc("[00:01.00]A\n[00:03.00]B", None), 500.0);
        assert_eq!(doc.lines[0].start, 1500.0);
        assert_eq!(current_index(&doc.lines, 1000.0), -1);
        assert_eq!(current_index(&doc.lines, 1600.0), 0);
        assert_eq!(current_index(&doc.lines, 3500.0), 1);
    }

    #[test]
    fn placeholder_single_line_pins_whole_song() {
        for text in ["纯音乐，请欣赏", "纯音乐 请欣赏", "此歌曲为没有填词的纯音乐，请您欣赏", "Instrumental"] {
            let mut doc = parse_lrc(&format!("[00:05.00]{text}"), Some(200.0));
            pin_placeholder_lines(&mut doc);
            assert_eq!(doc.lines[0].start, 0.0, "{text}");
            assert_eq!(doc.lines[0].end, PIN_END_MS, "{text}");
            assert_eq!(current_index(&doc.lines, 0.0), 0);
            assert_eq!(current_index(&doc.lines, 150_000.0), 0);
        }
    }

    #[test]
    fn placeholder_multi_line_pins_last_line_only() {
        let mut doc = parse_lrc("[00:01.00]Verse\n[00:10.00]纯音乐，请欣赏", None);
        pin_placeholder_lines(&mut doc);
        assert_eq!(doc.lines[0].end, 10_000.0);
        assert!(doc.lines[0].end < PIN_END_MS);
        assert_eq!(doc.lines[1].end, PIN_END_MS);
        // 普通多行歌词（最后一行不是占位行）保持原样
        let mut normal = parse_lrc("[00:01.00]A\n[00:05.00]B", None);
        let before = normal.lines[1].end;
        pin_placeholder_lines(&mut normal);
        assert_eq!(normal.lines[1].end, before);
    }
}
