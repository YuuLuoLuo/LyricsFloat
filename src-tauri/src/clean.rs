//! 标题清洗：把"视频标题 / 网页标题"还原成歌名。
//!
//! Windows 的 SMTC 只给一个标题字符串，视频类播放器（Bilibili、浏览器、各种
//! 桌面客户端）经常把整个视频标题塞进来：
//!
//! ```text
//! 【忆辰/苏染】要来感受两个萝莉在你怀里嬉皮打闹吗～《青鸟衔风》
//! ```
//!
//! 拿这串去网易云/QQ 音乐搜必然一无所获。这里做的是**只清洗搜索用的关键词**，
//! 界面显示、缓存归属仍然按播放器报的原始标题算 —— 用户看到的歌名不该被我们改写。
//!
//! 规则按"先精确后模糊"排：
//! 1. 去掉 `- 哔哩哔哩` / `_哔哩哔哩_bilibili` / ` - YouTube` 这类站点后缀；
//! 2. 标题里有 `《…》`（或 `〈〉`、`「」`、`『』`）就以书名号里的内容为准，
//!    这是投稿时最常见的写法；
//! 3. 否则删掉 `【…】[]（）()` 这些括注，它们通常是 UP 主、合集名、画质信息；
//! 4. 再剥掉结尾的 `官方MV` `动态歌词` `4K` `翻唱` 之类装饰词；
//! 5. 最后如果歌手是"歌手未知"，而标题是 `歌名 - 歌手` 的写法，就把后半截当歌手。

/// 站点名。出现在 ` - ` / ` | ` 这类分隔符之后时整段丢掉。
const SITES: &[&str] = &[
    "哔哩哔哩",
    "bilibili",
    "youtube music",
    "youtube",
    "腾讯视频",
    "爱奇艺",
    "优酷",
    "抖音",
    "西瓜视频",
    "网易云音乐",
    "网易云",
    "qq音乐",
    "酷狗音乐",
    "酷我音乐",
    "咪咕音乐",
    "spotify",
    "soundcloud",
    "acfun",
    "niconico",
];

/// 结尾的装饰词。从后往前反复剥，直到剥不动为止。
const NOISE: &[&str] = &[
    "官方mv",
    "官方版",
    "动画mv",
    "mv",
    "动态歌词",
    "动态歌詞",
    "歌词版",
    "字幕版",
    "中文字幕",
    "中字",
    "字幕",
    "高清",
    "超清",
    "蓝光",
    "无损",
    "高音质",
    "hires",
    "hi-res",
    "4k",
    "8k",
    "1080p",
    "720p",
    "60帧",
    "完整版",
    "动态",
    "纯享版",
    "纯享",
    "现场版",
    "翻唱版",
    "翻唱",
    "cover",
    "remix",
    "instrumental",
    "伴奏",
    "合集",
    "全曲",
];

/// 空的歌手值。播放器读不到歌手时会填这些，当成没填。
const NO_ARTIST: &[&str] = &[
    "",
    "-",
    "未知",
    "未知歌手",
    "未知艺术家",
    "歌手未知",
    "不详",
    "无",
    "unknown",
    "unknown artist",
    "none",
    "null",
    "n/a",
    "na",
];

/// 把播放器报的标题/歌手变成"适合拿去搜歌词"的关键词。
///
/// 清洗不出来（结果太短、太离谱）时原样返回，宁可搜不到也不要搜错。
pub fn search_terms(title: &str, artist: &str) -> (String, String) {
    let raw_title = title.trim();
    let raw_artist = if is_blank_artist(artist) {
        ""
    } else {
        artist.trim()
    };

    // 1) 站点后缀
    let stripped = strip_sites(raw_title);

    // 2)+3) 书名号优先，其次删括注
    let mut song = match last_quoted(&stripped, '《', '》')
        .or_else(|| last_quoted(&stripped, '〈', '〉'))
        .or_else(|| last_quoted(&stripped, '「', '」'))
        .or_else(|| last_quoted(&stripped, '『', '』'))
    {
        Some(s) => s,
        None => strip_brackets(&stripped),
    };

    // 4) 结尾装饰词
    song = strip_noise(&song);
    song = trim_separators(&song);

    // 括注全删完什么都不剩（整条标题都是括号）：退回原文
    if song.chars().count() < 2 {
        song = trim_separators(&strip_noise(&strip_sites(raw_title)));
    }
    if song.chars().count() < 2 {
        song = raw_title.to_string();
    }

    // 5) `歌名 - 歌手` 写法且播放器没报歌手：把后半截当歌手
    let mut singer = raw_artist.to_string();
    if singer.is_empty() {
        if let Some((a, b)) = split_dash(&song) {
            if b.chars().count() <= 24 && !looks_like_site(&b) {
                song = a;
                singer = b;
            }
        }
    }
    let singer = trim_separators(&singer);
    (song.trim().to_string(), singer)
}

/// 歌手归一化：空/占位词（"未知歌手" 等）当没填，其余去首尾空白。
/// 不做其它清洗，给「关闭标题清洗」时用。
pub fn normalize_artist(artist: &str) -> String {
    if is_blank_artist(artist) {
        String::new()
    } else {
        artist.trim().to_string()
    }
}

fn is_blank_artist(s: &str) -> bool {
    let t = s.trim().to_lowercase();
    NO_ARTIST.contains(&t.as_str())
}

fn looks_like_site(s: &str) -> bool {
    let t = s.to_lowercase();
    SITES.iter().any(|x| t.contains(x))
}

/// 去掉 ` - 哔哩哔哩`、`_哔哩哔哩_bilibili` 这类后缀。可能连着好几个，循环剥。
fn strip_sites(s: &str) -> String {
    let seps = [" - ", " – ", " — ", " | ", " ｜ ", " _ ", "_", "｜", "|"];
    let mut cur = s.trim().to_string();
    for _ in 0..4 {
        let mut cut = None;
        for sep in seps {
            if let Some(pos) = cur.rfind(sep) {
                let tail = cur[pos + sep.len()..].trim();
                if !tail.is_empty() && looks_like_site(tail) {
                    cut = Some(pos);
                    break;
                }
            }
        }
        match cut {
            Some(pos) if pos > 0 => cur = cur[..pos].trim_end().to_string(),
            _ => break,
        }
    }
    cur
}

/// 取最后一对书名号里的内容。倒着找，`《…》《…》` 时以后面那个为准。
fn last_quoted(s: &str, open: char, close: char) -> Option<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut end = None;
    for i in (0..chars.len()).rev() {
        if chars[i] == close {
            end = Some(i);
            break;
        }
    }
    let end = end?;
    let mut start = None;
    for i in (0..end).rev() {
        if chars[i] == open {
            start = Some(i);
            break;
        }
    }
    let start = start?;
    let inner: String = chars[start + 1..end].iter().collect();
    let inner = inner.trim();
    if inner.chars().count() >= 2 {
        Some(inner.to_string())
    } else {
        None
    }
}

/// 删掉成对的括注（含括号本身）。没配对的孤立左括号留着不动，免得误删正文。
fn strip_brackets(s: &str) -> String {
    const PAIRS: [(char, char); 6] = [
        ('【', '】'),
        ('[', ']'),
        ('（', '）'),
        ('(', ')'),
        ('〖', '〗'),
        ('〔', '〕'),
    ];
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut skipped = false;
        for (open, close) in PAIRS {
            if c == open {
                if let Some(rel) = chars[i + 1..].iter().position(|&x| x == close) {
                    i += rel + 2;
                    skipped = true;
                    break;
                }
            }
        }
        if skipped {
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// 反复剥结尾的装饰词
fn strip_noise(s: &str) -> String {
    let mut cur = trim_separators(s);
    for _ in 0..6 {
        let low = cur.to_lowercase();
        let mut hit = None;
        for w in NOISE {
            if low.ends_with(w) {
                // 按字符数截，别用字节下标 —— 中英混排时字节边界会切碎字符
                let keep: String = cur
                    .chars()
                    .take(cur.chars().count() - w.chars().count())
                    .collect();
                hit = Some(keep);
                break;
            }
        }
        match hit {
            Some(k) => cur = trim_separators(&k),
            None => break,
        }
    }
    cur
}

/// 去掉两端的分隔符和空白
fn trim_separators(s: &str) -> String {
    let cut = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '-' | '–' | '—' | '|' | '｜' | '_' | '/' | '\\' | '、' | ',' | '，' | '.' | '。'
                    | '·' | ':' | '：' | '~' | '～' | '"' | '\'' | '“' | '”' | '‘' | '’'
                    | '《' | '》' | '「' | '」'
            )
    };
    s.trim_matches(cut).to_string()
}

/// `歌名 - 歌手` 拆分：取最后一个分隔符，左右都非空才算
fn split_dash(s: &str) -> Option<(String, String)> {
    for sep in [" - ", " – ", " — ", "-"] {
        if let Some(pos) = s.rfind(sep) {
            let a = s[..pos].trim();
            let b = s[pos + sep.len()..].trim();
            if a.chars().count() >= 2 && !b.is_empty() {
                return Some((a.to_string(), b.to_string()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::search_terms;

    fn t(title: &str, artist: &str) -> (String, String) {
        search_terms(title, artist)
    }

    #[test]
    fn keeps_clean_titles_untouched() {
        assert_eq!(t("跑！", "忆辰Rebacca"), ("跑！".into(), "忆辰Rebacca".into()));
        assert_eq!(t("晴天", "周杰伦"), ("晴天".into(), "周杰伦".into()));
    }

    #[test]
    fn extracts_song_from_book_quotes() {
        // BiliMusic 实际报的那条
        let (s, a) = t(
            "【忆辰/苏染】要来感受两个萝莉在你怀里嬉皮打闹吗～《青鸟衔风》",
            "歌手未知",
        );
        assert_eq!(s, "青鸟衔风");
        assert_eq!(a, "");
    }

    #[test]
    fn takes_last_book_quote() {
        let (s, _) = t("【合集】《旧歌》《新歌》", "");
        assert_eq!(s, "新歌");
    }

    #[test]
    fn drops_bracket_groups() {
        let (s, _) = t("【4K】某某某的翻唱 原曲", "歌手未知");
        assert_eq!(s, "某某某的翻唱 原曲");
    }

    #[test]
    fn drops_site_suffix() {
        assert_eq!(t("青鸟衔风 - 哔哩哔哩", "").0, "青鸟衔风");
        assert_eq!(t("青鸟衔风_哔哩哔哩_bilibili", "").0, "青鸟衔风");
        assert_eq!(t("晴天 - YouTube", "").0, "晴天");
    }

    #[test]
    fn strips_noise_words() {
        assert_eq!(t("晴天 官方MV", "").0, "晴天");
        assert_eq!(t("晴天 动态歌词版", "").0, "晴天");
        assert_eq!(t("晴天 4K", "").0, "晴天");
    }

    #[test]
    fn splits_song_and_artist_when_artist_missing() {
        let (s, a) = t("青鸟衔风 - 忆辰Rebacca", "歌手未知");
        assert_eq!(s, "青鸟衔风");
        assert_eq!(a, "忆辰Rebacca");
    }

    #[test]
    fn falls_back_to_raw_when_nothing_left() {
        // 只有括注的标题：不能清成空串
        let (s, _) = t("【纯音乐】", "");
        assert!(!s.is_empty());
    }

    #[test]
    fn treats_placeholder_artist_as_empty() {
        assert_eq!(t("晴天", "未知").1, "");
        assert_eq!(t("晴天", "Unknown").1, "");
        assert_eq!(t("晴天", "-").1, "");
    }
}
