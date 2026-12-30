//! 歌词获取：多源聚合，统一打分后取最优，结果落盘缓存。
//!
//! 三个源：网易云、LRCLIB、lrc.cx（酷狗镜像，免 key）。
//!
//! 早先是"顺序短路"（谁先返回用谁）。问题在于先到的差结果会赢：网易云没有版权时
//! 搜出来的全是「搁浅（Cover）」「阿杰」这类条目，而 `norm()` 会把括号内容剥掉，
//! 于是蹭名条目拿到「歌名完全相同」的满分，永远轮不到 LRCLIB 里的原版。
//! 现在改成把候选全拉回来，用同一套规则打分再挑。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 标题清洗开关（实验性设置，默认开）。
/// 关掉后搜索关键词原样用播放器报的歌名/歌手 —— 有些播放器本身报得很准，
/// 清洗反而会把歌名里合法的括号/书名号/后缀删掉。
static TITLE_CLEAN: AtomicBool = AtomicBool::new(true);

#[tauri::command]
pub fn set_title_clean(on: bool) {
    TITLE_CLEAN.store(on, Ordering::Relaxed);
    crate::logbuf::info(if on {
        "标题清洗：开"
    } else {
        "标题清洗：关（直接用原始歌名/歌手搜索）"
    });
}

/// 自动搜索用的关键词：清洗开 → 走 clean::search_terms；关 → 原标题/歌手（只做歌手归一化）。
fn auto_terms(title: &str, artist: &str) -> (String, String) {
    if TITLE_CLEAN.load(Ordering::Relaxed) {
        crate::clean::search_terms(title, artist)
    } else {
        (
            title.trim().to_string(),
            crate::clean::normalize_artist(artist),
        )
    }
}

use serde::{Deserialize, Serialize};

pub(crate) const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

/// LRCLIB 的 API 条款要求客户端在 User-Agent 里表明身份（名字/版本/项目地址），
/// 否则会被当成未标识客户端按较低的限速档处理。只用于内置 LRCLIB 的请求，
/// 其余源与自定义源仍用浏览器 UA（部分站点会拒绝非浏览器 UA）。
pub(crate) const UA_LRCLIB: &str = concat!(
    "LyricsFloat/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/YuuLuoLuo/LyricsFloat)"
);

/// 匹配算法版本，参与缓存 key 的哈希。
/// 改了打分规则就 +1：用户不用手动清缓存，旧结果自动作废。
const MATCH_VERSION: u32 = 6;

const SRC_NETEASE: &str = "netease";
const SRC_LRCLIB: &str = "lrclib";
const SRC_LRCCX: &str = "lrccx";
const SRC_LOCAL: &str = "local";

/// 低于这个分不算"有效歌词"。宁可报没有，也别把营销号条目放上词板。
pub(crate) const MIN_SCORE: f64 = 30.0;

/// 词源优先级成立的门槛：歌名完全相同就是 60 分。
/// 高于它说明这一条至少"就是这首歌"，才值得为它压过下面的词源。
const GOOD_MATCH: f64 = 60.0;

/// 前端手动填的搜索关键词。
///
/// 给了就直接拿它去搜，不再走标题清洗 —— 这是"歌名/歌手本身就错了"时的唯一出路
/// （播客、游戏 BGM、只有集数的视频标题，清洗救不回来）。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SearchQuery {
    pub title: String,
    pub artist: String,
}

/// 前端传来的词源项。数组顺序 = 用户的优先级（上面优先）。
#[derive(Clone, Debug, Default, Deserialize)]
pub struct SourceSpec {
    /// 内置源是 netease/lrclib/lrccx；本地源是 `local:<路径哈希>`；自定义源是 `custom:<时间戳>`
    pub id: String,
    /// `builtin`、`local` 或 `custom`
    #[serde(default)]
    pub kind: String,
    /// 仅本地源：文件夹绝对路径
    #[serde(default)]
    pub path: String,
    /// 显示名（自定义源/本地源用；内置源可留空）
    #[serde(default)]
    pub name: String,
    /// 仅自定义源：URL 模板与 JSON 路径配置
    #[serde(default)]
    pub custom: Option<crate::custom_source::CustomConfig>,
}

/// 词源组合的稳定签名，进缓存 key：换了词源、改了顺序、换了本地文件夹都要重搜。
fn source_sig(sources: &[SourceSpec]) -> String {
    sources
        .iter()
        .map(|s| match &s.custom {
            // 自定义源的整份配置都进签名：改了模板/路径后旧缓存自动不命中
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

fn source_label(id: &str) -> &'static str {
    match id {
        SRC_NETEASE => "网易云",
        SRC_LRCLIB => "LRCLIB",
        SRC_LRCCX => "lrc.cx",
        SRC_LOCAL => "本地",
        _ => "未知",
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct LyricResult {
    pub lrc: String,
    pub trans: String,
    pub yrc: String,
    /// 词源显示名（写日志和界面用）
    pub source: String,
    /// 词源标识：netease / lrclib / lrccx
    #[serde(default)]
    pub source_id: String,
    pub matched_title: String,
    pub matched_artist: String,
}

/// 一条候选，给设置页的「歌词源」板块展示用。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LyricCandidate {
    pub source: String,
    pub source_id: String,
    pub title: String,
    pub artist: String,
    pub duration: f64,
    pub synced: bool,
    pub score: f64,
    /// 这条是不是最后真正用上的那条
    pub chosen: bool,
}

/// 最近一次取词的候选清单。设置页轮询它来画板块，省得自己再发一遍网络请求。
#[derive(Clone, Debug, Serialize)]
pub struct CandidateBoard {
    /// 这份清单对应的曲目（title\u{1}artist），前端比对后决定要不要显示
    pub track: String,
    /// 读清单那一刻**正在播放**的曲目。
    ///
    /// 前端原来拿自己窗口里的 `runtime.trackTitle` 去和 `track` 比，只要两边
    /// 有一边慢半拍（设置窗还没收到新 tick、或者标题里多了个空格）就会永远
    /// 卡在"正在换成这首歌的搜索结果…"。改成由后端给出权威值：
    /// `track != current` 就是"清单还是上一首的"，不用前端猜。
    pub current: String,
    pub prefer: String,
    pub items: Vec<LyricCandidate>,
    /// 发起这次搜索的时刻（epoch ms）。
    ///
    /// 快速连点词源时会有多个请求同时在跑，完成顺序和发起顺序无关。
    /// 没有这个时间戳，"先发后到"的旧结果会把新结果盖掉 ——
    /// 用户看到的就是"切过去半天，结果又跳回上一个源的列表"。
    pub at: u64,
}

static LAST: Mutex<Option<CandidateBoard>> = Mutex::new(None);

/// 上一次真实搜索的结果：(曲目, 词源签名, 搜索关键词, 候选, 取词句柄)。
///
/// 用户点候选时 `pick` 变了、缓存 key 也就变了，按理要重新搜一遍网络才能拿到
/// 那条的歌词。把句柄留在这里，点候选就只是"从上次那批里取一条"，
/// 不再等一轮 1~2 秒的搜索。
///
/// 关键词也要一起存：自动搜出来的那批句柄回答不了"手动匹配搜的这一组"，
/// 拿错了就是"点了没反应、直接掉回自动"。
static LAST_SEARCH: Mutex<Option<(String, String, String, Vec<LyricCandidate>, Vec<Handle>)>> =
    Mutex::new(None);

/// 正在跑的后台补全搜索：(曲目+词源+关键词, 登记时刻)。
///
/// 词板窗口和设置窗口**各自**会取一次词，同一首歌同一套词源于是会同时起两份补全。
/// 快速切歌时这等于把请求量直接翻倍，网易云的搜索接口被连续打十几次之后会开始
/// 返回空列表（实测 48ms 就回了个空，40 秒后再搜同一首又正常有 2 条）。
/// 表现出来就是"切了几首之后，后面几首的候选永远是零条"。
static INFLIGHT: Mutex<Option<Vec<(String, u64)>>> = Mutex::new(None);

/// 登记一次后台搜索；已经有同一首在跑就返回 false（让它去搜，别重复请求）。
fn inflight_claim(key: &str) -> bool {
    let now = now_ms();
    let Ok(mut g) = INFLIGHT.lock() else {
        return false;
    };
    let list = g.get_or_insert_with(Vec::new);
    // 兜底清理：卡住不返回（线程 panic 之类）的登记超过 30 秒就作废
    list.retain(|(_, t)| now.saturating_sub(*t) < 30_000);
    if list.iter().any(|(k, _)| k == key) {
        return false;
    }
    list.push((key.to_string(), now));
    true
}

fn inflight_done(key: &str) {
    if let Ok(mut g) = INFLIGHT.lock() {
        if let Some(list) = g.as_mut() {
            list.retain(|(k, _)| k != key);
        }
    }
}

#[tauri::command]
pub fn last_candidates() -> Option<CandidateBoard> {
    let mut b = LAST.lock().ok().and_then(|g| g.as_ref().cloned())?;
    // 读的这一刻正在播的是哪首，由后端说了算（见 `CandidateBoard::current` 的注释）
    b.current = crate::player::current_track();
    Some(b)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 写入候选清单，带"新旧"判定：更早发起、更晚返回的请求不许覆盖更新的清单。
///
/// **判断只看发起时刻，不看是不是同一首歌**。以前只在 track 相同时才比较，
/// 于是切歌时上一首还在跑的搜索（LRCLIB 一次能拖到 10 秒）回来得晚，
/// 照样把新歌的清单整个顶掉 —— 歌词页看到的就是"刚搜出来一堆，突然变成没有结果"。
/// 现在先发起的请求无论哪首歌都是过期结果，一律丢掉。
fn store_board(board: CandidateBoard, at: u64) {
    if let Ok(mut g) = LAST.lock() {
        if let Some(old) = g.as_ref() {
            if old.at > at {
                crate::logbuf::info(&format!(
                    "丢弃过期的候选清单：{}（发起于 {at}，当前清单 {} 发起于 {}）",
                    board.track, old.track, old.at
                ));
                return;
            }
        }
        crate::logbuf::info(&format!(
            "候选板更新：{} → {} 条（发起 {}）",
            board.track.replace('\u{1}', " - "),
            board.items.len(),
            board.at
        ));
        *g = Some(board);
    }
}

fn publish_candidates(
    title: &str,
    artist: &str,
    prefer: &str,
    items: &[LyricCandidate],
    chosen: Option<usize>,
    at: u64,
) {
    let track = track_key(title, artist);

    // 空结果不许盖掉已经有的清单。
    //
    // 快速连点词源时会有好几个请求同时在跑，某个源恰好这会儿网络抽风返回空，
    // 一旦覆盖，用户看到的就是"刚还有一堆，切一下就全没了"。宁可留着上一份
    // （至少能点选），也不要闪成一片空白。
    //
    // 注意这里**不看新旧**：空结果再新也没内容可看，留着旧的永远更好。
    // 换歌时 track 不同，照样会正常换成新歌的清单。
    if items.is_empty() {
        if let Ok(g) = LAST.lock() {
            if let Some(old) = g.as_ref() {
                if old.track == track && !old.items.is_empty() {
                    return;
                }
            }
        }
    }

    // 只有够格的候选才进清单。设置页就不再自己按分数筛一遍 ——
    // 以前两边各筛一次，一旦清单里的 score 丢了/变了（旧缓存、手写的导入文件），
    // 前端就只剩 chosen 那一条，看着像"自动只搜到一条"。
    let mut list: Vec<LyricCandidate> = Vec::with_capacity(items.len());
    let mut keep_chosen = None;
    for (i, c) in items.iter().enumerate() {
        if c.score >= MIN_SCORE || chosen == Some(i) {
            if chosen == Some(i) {
                keep_chosen = Some(list.len());
            }
            list.push(c.clone());
        }
    }
    if list.is_empty() {
        // 全都低于阈值：宁可都留着让用户自己挑，也别摆一个空清单
        list = items.to_vec();
        keep_chosen = chosen;
    }
    for (i, c) in list.iter_mut().enumerate() {
        c.chosen = keep_chosen == Some(i);
    }
    store_board(
        CandidateBoard {
            current: track.clone(),
            track,
            prefer: prefer.to_string(),
            items: list,
            at,
        },
        at,
    );
}

/// 前端也用这个拼串来核对"这份候选是不是当前这首"
pub fn track_key(title: &str, artist: &str) -> String {
    format!("{title}\u{1}{artist}")
}

#[tauri::command]
pub async fn fetch_lyric(
    title: String,
    artist: String,
    duration: f64,
    // 已启用、按优先级排好序的词源。空数组 = 没有可用词源。
    sources: Option<Vec<SourceSpec>>,
    pick: Option<String>,
    // 手动匹配的关键词。None = 按标题清洗后的结果自动搜
    query: Option<SearchQuery>,
) -> Result<Option<LyricResult>, String> {
    let sources = sources.unwrap_or_default();
    let pick = pick.unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || {
        fetch_sync(&title, &artist, duration, &sources, &pick, query.as_ref())
    })
    .await
    .map_err(|e| e.to_string())
}

/// 自动匹配会用的搜索关键词（清洗后的结果）。设置页切到「手动」时拿它预填输入框。
#[tauri::command]
pub fn lyric_terms(title: String, artist: String) -> SearchQuery {
    let (t, a) = auto_terms(&title, &artist);
    SearchQuery { title: t, artist: a }
}

/// 候选的稳定标识：用户点了某一条就把它记下来，下次按这个直接取那一份。
/// 不用下标 —— 同一个源的结果顺序不保证稳定。
fn candidate_id(c: &LyricCandidate) -> String {
    format!("{}|{}|{}", c.source_id, c.title, c.artist)
}

pub(crate) fn fetch_sync(
    title: &str,
    artist: &str,
    duration: f64,
    sources: &[SourceSpec],
    pick: &str,
    query: Option<&SearchQuery>,
) -> Option<LyricResult> {
    // 发起时刻。回来得晚不代表更新的选择，竞态判定用它而不是完成时刻。
    let started = now_ms();
    let sig = source_sig(sources);
    // 身份仍用播放器报的原始标题（前端也按它比对）。
    // 搜索关键词：手动匹配给了就用它，否则用清洗后的结果 ——
    // B 站/浏览器这类播放器塞过来的常是整条视频标题，直接搜必然落空。
    let (q_title, q_artist) = match query {
        Some(q) if !q.title.trim().is_empty() => {
            let t = q.title.trim().to_string();
            let a = q.artist.trim().to_string();
            crate::logbuf::info(&format!("按手动匹配搜索：{t} - {a}"));
            (t, a)
        }
        _ => auto_terms(title, artist),
    };
    if q_title != title || q_artist != artist {
        crate::logbuf::info(&format!(
            "标题清洗：{title} - {artist} → {q_title} - {q_artist}"
        ));
    }
    let track = track_key(title, artist);
    let qkey = track_key(&q_title, &q_artist);
    let key = cache_key(&q_title, &q_artist, &sig, pick);

    // 点候选时优先复用同一套词源、同一组关键词上次的搜索结果，
    // 省掉一整轮网络请求
    let reused = if pick.is_empty() {
        None
    } else {
        LAST_SEARCH
            .lock()
            .ok()
            .and_then(|g| g.as_ref().cloned())
            .filter(|(t, s, q, c, _)| *t == track && *s == sig && *q == qkey && !c.is_empty())
    };

    if let Some(hit) = read_cache(&key) {
        let board = LAST.lock().ok().and_then(|g| g.as_ref().cloned());
        // 清单是**另一套词源**搜出来的（刚启停了某个源、或改了顺序）：
        // 它回答的是上一次的问题，不能拿来当这次的结果。缓存只当歌词兜底，
        // 下面照常完整搜一遍，把清单换成当前这套词源的。
        //
        // 这正是"关掉网易云再打开，只剩一条"的成因：重新打开的签名回到
        // 更早那次搜索，缓存命中就直接返回了，清单还停在上一次的残缺结果上。
        let stale = matches!(&board, Some(b) if b.track == track && b.prefer != sig);
        if !stale {
            crate::logbuf::info(&format!(
                "歌词命中缓存：{title} - {artist}（{} → {} / {}）",
                hit.source, hit.matched_title, hit.matched_artist
            ));
            // 缓存里只有一条结果，但板块要的是"这次搜到了哪些"。
            // 同曲已有完整清单就留着，只把选中标到缓存那条上；
            // 实在没有清单才发单条垫底。
            match board {
                Some(mut b) if b.track == track && b.items.len() > 1 => {
                    b.prefer = sig.clone();
                    for c in b.items.iter_mut() {
                        c.chosen = c.source_id == hit.source_id
                            && c.title == hit.matched_title
                            && c.artist == hit.matched_artist;
                    }
                    if let Ok(mut g) = LAST.lock() {
                        *g = Some(b);
                    }
                }
                _ => {
                    // 上次搜到的完整清单直接铺开 —— 命中缓存本来就不该再等一轮网络。
                    // 源限流时空手而归的那一轮会让候选只剩一条，看着就像"搜不到"。
                    let saved = read_board_cache(&key, &sig);
                    let same_sig = matches!(&saved, Some((_, true)));
                    let base = match saved {
                        Some((items, _)) => items,
                        None => vec![LyricCandidate {
                            source: hit.source.clone(),
                            source_id: hit.source_id.clone(),
                            title: hit.matched_title.clone(),
                            artist: hit.matched_artist.clone(),
                            duration,
                            synced: true,
                            score: 0.0,
                            chosen: false,
                        }],
                    };
                    // 这次实际用的是哪条：缓存里的 id / 曲名 / 歌手对得上的那一条。
                    // 只有一条时就是它本身（哪怕 id 因为源改名对不上）。
                    let chosen = base
                        .iter()
                        .position(|c| {
                            c.source_id == hit.source_id
                                && c.title == hit.matched_title
                                && c.artist == hit.matched_artist
                        })
                        .or(if base.len() == 1 { Some(0) } else { None });
                    let saved_n = base.len();
                    publish_candidates(title, artist, &sig, &base, chosen, started);
                    if saved_n > 1 {
                        crate::logbuf::info(&format!(
                            "命中缓存，候选清单沿用上次搜到的 {saved_n} 条{}",
                            if same_sig { "" } else { "（词源变过，稍后刷新）" }
                        ));
                    } else {
                        // 没有可用的清单，只能先摆这一条。后台补全会补上；
                        // 要是补全也失败，这行就是排查的起点。
                        crate::logbuf::warn(&format!(
                            "命中缓存但没有候选清单，先只摆 1 条（key={key} 词源={sig}）"
                        ));
                    }
                    // 缓存只带回"当初选中的那一条"，而候选板块要的是"这次搜到了哪些"。
                    // 不补这一轮的话，凡是从缓存进来的歌候选列表永远只有一条 ——
                    // 快速切歌时尤其是这样（每首都命中缓存，于是每首都只剩一条）。
                    // 放到后台线程：歌词已经能显示了，没道理让它等这一两秒的联网。
                    let (bt, ba) = (title.to_string(), artist.to_string());
                    let (bq, bqa) = (q_title.clone(), q_artist.clone());
                    let (bsig, btrack, bqkey) = (sig.clone(), track.clone(), qkey.clone());
                    let bkey = key.clone();
                    let bsrc = sources.to_vec();
                    let want = (
                        hit.source_id.clone(),
                        hit.matched_title.clone(),
                        hit.matched_artist.clone(),
                    );
                    let ifl = format!("{btrack}\u{1}{bsig}\u{1}{bqkey}");
                    std::thread::spawn(move || {
                        // 快速连切时每首都去补一遍纯属浪费，而且会把网易云打到限流。
                        // 等一拍，确认还停在这首歌再搜 —— 连切时只有最后留下的那首值得搜。
                        std::thread::sleep(std::time::Duration::from_millis(450));
                        // 只有"确实换成别的歌了"才放弃；LATEST 为空说明播放器这拍没上报，
                        // 恰恰更需要这一轮搜索。
                        let cur = crate::player::current_track();
                        if !cur.is_empty() && cur != btrack {
                            return;
                        }
                        let mut got = (Vec::new(), Vec::new());
                        for attempt in 0..2 {
                            // 两个窗口各取一次词 = 两份完全一样的补全，留一份就够
                            if !inflight_claim(&ifl) {
                                return;
                            }
                            got = collect(&bq, &bqa, duration, &bsrc);
                            inflight_done(&ifl);
                            if !got.0.is_empty() {
                                break;
                            }
                            if attempt == 1 {
                                // 空结果也要留一行：之前静默 return，日志里看不到任何痕迹，
                                // "候选一直是零条"根本没法查。
                                crate::logbuf::info(&format!(
                                    "缓存命中后补全候选清单：{bt} - {ba}（0 条，重试后仍没搜到）"
                                ));
                                return;
                            }
                            // 一次全是空，多半是短时间请求太多被源限流了。等一拍再试一次，
                            // 这会儿前面几首的补全也都跑完了，不用跟它们抢。
                            std::thread::sleep(std::time::Duration::from_millis(1800));
                            let cur = crate::player::current_track();
                            if !cur.is_empty() && cur != btrack {
                                return;
                            }
                        }
                        let (cands, handles) = got;
                        if cands.is_empty() {
                            return;
                        }
                        let chosen = cands.iter().position(|c| {
                            c.source_id == want.0 && c.title == want.1 && c.artist == want.2
                        });
                        if let Ok(mut g) = LAST_SEARCH.lock() {
                            *g = Some((
                                btrack,
                                bsig.clone(),
                                bqkey,
                                cands.clone(),
                                handles,
                            ));
                        }
                        // 存一份完整清单：下次切回这首（哪怕网络抽风）也能立刻铺开
                        write_board_cache(&bkey, &bsig, &cands);
                        publish_candidates(&bt, &ba, &bsig, &cands, chosen, started);
                        crate::logbuf::info(&format!(
                            "缓存命中后补全候选清单：{bt} - {ba}（{} 条）",
                            cands.len()
                        ));
                    });
                }
            }
            return Some(hit);
        }
        crate::logbuf::info(&format!(
            "缓存里的歌词对应另一套词源，重新搜索候选：{title} - {artist}"
        ));
    }

    let t0 = Instant::now();
    let (cands, handles) = match reused {
        Some((_, _, _, c, h)) => {
            crate::logbuf::info(&format!(
                "复用上次搜索结果装载用户选择：{title} - {artist}（{} 条候选）",
                c.len()
            ));
            (c, h)
        }
        None => {
            let got = collect(&q_title, &q_artist, duration, sources);
            // 留一份给"点候选"用。句柄里只有元数据和 lrc.cx 那一份文本，不大。
            // **空结果不存**：断网时搜出 0 条也会写进来，之后联网了点候选会一直
            // "复用上次搜索结果（0 条候选）"，歌词永远装不上。
            if !got.0.is_empty() {
                if let Ok(mut g) = LAST_SEARCH.lock() {
                    *g = Some((
                        track.clone(),
                        sig.clone(),
                        qkey.clone(),
                        got.0.clone(),
                        got.1.clone(),
                    ));
                }
            }
            got
        }
    };

    // 用户手动点过某一条：优先用它。这一条这次取不到（词源没了、曲库改名、
    // 记着的是很久以前的选择）就退回自动打分 —— 记着的选择失效时宁可给份
    // 能看的歌词，也不要让词板整个空掉。日志里留一行，便于排查"为什么不按我选的"。
    if !pick.is_empty() {
        let hit = cands
            .iter()
            .position(|c| candidate_id(c) == pick)
            .and_then(|idx| take_lyric(&handles[idx]).map(|r| (idx, r)));
        if let Some((idx, r)) = hit {
            crate::logbuf::info(&format!(
                "歌词按用户选择装载：{title} - {artist} → {} / {}（{}，耗时 {}ms）",
                r.matched_title,
                r.matched_artist,
                r.source,
                t0.elapsed().as_millis()
            ));
            write_cache(&key, &r);
            publish_candidates(title, artist, &sig, &cands, Some(idx), started);
            return Some(r);
        }
        crate::logbuf::warn(&format!(
            "记住的候选这次取不到，退回自动打分：{title} - {artist}（{pick}）"
        ));
    }

    publish_candidates(title, artist, &sig, &cands, None, started);
    // 候选板/清单的曲目身份必须用**原始**标题歌手（与播放器 current_track 一致），
    // 不能用清洗后的搜索词：否则 board.track 对不上 current，设置页会一直停在
    // "正在换成这首歌的搜索结果…"。
    pick_best(title, artist, sources, &key, t0, started, cands, handles)
}

/// 按词源优先级挑首选：从上往下找第一个"歌名对得上"的源，取它分数最高的那条。
///
/// 阈值是 `GOOD_MATCH`（歌名完全相同 60 分）。低于这个分说明只是歌名沾边
/// （蹭名条目被压到 45），换下一个源更划算。
fn claim_index(cands: &[LyricCandidate], sources: &[SourceSpec]) -> Option<usize> {
    let prio = |id: &str| {
        sources
            .iter()
            .position(|s| s.id == id)
            .unwrap_or(usize::MAX)
    };

    let mut best: Option<usize> = None;
    for (i, c) in cands.iter().enumerate() {
        if c.score < GOOD_MATCH {
            continue;
        }
        let p = prio(&c.source_id);
        match best {
            None => best = Some(i),
            Some(j) => {
                let bp = prio(&cands[j].source_id);
                if p < bp || (p == bp && c.score > cands[j].score) {
                    best = Some(i);
                }
            }
        }
    }
    best
}

/// 自动模式：**词源优先级优先**，同一个源里再比分数。
///
/// 以前是先全局比分数，只在同分时才看优先级 —— 结果网易云永远赢：它有时长信息，
/// 分数天生比本地文件高 24 分（60 歌名 + 26 歌手 + 24 时长）。用户把本地文件夹
/// 拖到第一位也不管用，看到的就是"明明本地最优先，却选了网易云"。
///
/// 现在：按优先级从上往下，第一个有"歌名对得上"候选的源说了算；它取不出有效歌词，
/// 才顺延到下一个源。所有源都够不着 GOOD_MATCH 时，退回全局最高分（宁可差一点也别没有）。
fn pick_best(
    title: &str,
    artist: &str,
    sources: &[SourceSpec],
    key: &str,
    t0: Instant,
    started: u64,
    cands: Vec<LyricCandidate>,
    handles: Vec<Handle>,
) -> Option<LyricResult> {
    let prio = |id: &str| {
        sources
            .iter()
            .position(|s| s.id == id)
            .unwrap_or(usize::MAX)
    };
    let by_score = |a: &usize, b: &usize| {
        cands[*b]
            .score
            .partial_cmp(&cands[*a].score)
            .unwrap_or(std::cmp::Ordering::Equal)
    };

    // 首选那条排最前；同一个源里其它够格的跟着试；剩下的按分数兜底
    let claim = claim_index(&cands, sources);
    let mut order: Vec<usize> = Vec::with_capacity(cands.len());
    if let Some(first) = claim {
        let src = cands[first].source_id.clone();
        let mut same: Vec<usize> = (0..cands.len())
            .filter(|i| cands[*i].source_id == src && cands[*i].score >= GOOD_MATCH)
            .collect();
        same.sort_by(&by_score);
        order.extend(same);
    }
    let mut rest: Vec<usize> = (0..cands.len())
        .filter(|i| !order.contains(i))
        .collect();
    rest.sort_by(|a, b| by_score(a, b).then_with(|| prio(&cands[*a].source_id).cmp(&prio(&cands[*b].source_id))));
    order.extend(rest);

    for idx in order {
        if cands[idx].score < MIN_SCORE {
            break;
        }
        if let Some(r) = take_lyric(&handles[idx]) {
            crate::logbuf::info(&format!(
                "歌词选定：{title} - {artist} → {} / {}（{}，{} 分，{}，耗时 {}ms）",
                r.matched_title,
                r.matched_artist,
                r.source,
                cands[idx].score as i64,
                if Some(idx) == claim { "优先级首选" } else { "顺延" },
                t0.elapsed().as_millis()
            ));
            write_cache(key, &r);
            let sig = source_sig(sources);
            // 记下这次搜到的完整清单：下次命中缓存不用再联网也能铺开候选
            write_board_cache(key, &sig, &cands);
            publish_candidates(title, artist, &sig, &cands, Some(idx), started);
            return Some(r);
        }
        crate::logbuf::warn(&format!(
            "候选无有效歌词，退下一条：{} / {}（{}，{} 分）",
            cands[idx].title, cands[idx].artist, cands[idx].source, cands[idx].score as i64
        ));
    }

    crate::logbuf::warn(&format!(
        "歌词匹配失败：{title} - {artist}（{} 条候选全部无效，耗时 {}ms）",
        cands.len(),
        t0.elapsed().as_millis()
    ));
    None
}

// ---------------------------------------------------------------- 汇总

#[derive(Clone)]
enum Handle {
    Netease {
        id: i64,
        title: String,
        artist: String,
    },
    Lrclib(LrItem),
    Lrccx {
        lrc: String,
        title: String,
        artist: String,
    },
    /// 本地文件：路径 + 文件名推出的曲名/歌手，取歌词时直接读盘
    Local {
        path: PathBuf,
        title: String,
        artist: String,
        source: String,
    },
    /// 自定义在线源：句柄里留着配置和候选 id，取歌词时再按 lyricUrl 请求一次
    Custom {
        cfg: crate::custom_source::CustomConfig,
        id: String,
        title: String,
        artist: String,
        source: String,
        source_id: String,
    },
}

/// 自定义源：搜一次并包成统一的候选 + 取词句柄。
fn custom_candidates(
    source_id: &str,
    label: &str,
    cfg: &crate::custom_source::CustomConfig,
    title: &str,
    artist: &str,
    duration: f64,
) -> Vec<(LyricCandidate, Handle)> {
    match crate::custom_source::search(cfg, title, artist, duration) {
        Ok(out) => out
            .hits
            .into_iter()
            .map(|h| {
                (
                    LyricCandidate {
                        source: label.to_string(),
                        source_id: source_id.to_string(),
                        title: h.title.clone(),
                        artist: h.artist.clone(),
                        duration: h.duration,
                        synced: true,
                        score: h.score,
                        chosen: false,
                    },
                    Handle::Custom {
                        cfg: cfg.clone(),
                        id: h.id,
                        title: h.title,
                        artist: h.artist,
                        source: label.to_string(),
                        source_id: source_id.to_string(),
                    },
                )
            })
            .collect(),
        Err(e) => {
            crate::logbuf::warn(&format!(
                "自定义词源 {label} 搜索失败（{}）：{}",
                e.stage, e.message
            ));
            Vec::new()
        }
    }
}

/// 按用户排好的优先级搜一遍全部词源。
///
/// 远端源各开一个线程并行：串行的话"网易云 0.3s + LRCLIB 1s + lrc.cx 1.5s"会累加，
/// 每次切歌都要等两秒多。并行之后总耗时约等于最慢的那个。
/// 本地源是扫盘，直接同步做。
fn collect(
    title: &str,
    artist: &str,
    duration: f64,
    sources: &[SourceSpec],
) -> (Vec<LyricCandidate>, Vec<Handle>) {
    let mut parts: Vec<(usize, Vec<(LyricCandidate, Handle)>)> = Vec::new();

    std::thread::scope(|scope| {
        let mut jobs = Vec::new();

        for (i, spec) in sources.iter().enumerate() {
            if spec.kind == "local" {
                let got = local_candidates(&spec.id, &spec.path, title, artist, duration);
                parts.push((i, got));
                continue;
            }
            let spec = spec.clone();
            let t = title.to_string();
            let a = artist.to_string();
            jobs.push((
                i,
                scope.spawn(move || {
                    let t0 = Instant::now();
                    // 日志里的显示名：自定义源用自己的名字，内置源用固定标签
                    let label = if spec.kind == "custom" && !spec.name.trim().is_empty() {
                        spec.name.trim().to_string()
                    } else if spec.kind == "custom" {
                        "自定义".to_string()
                    } else {
                        source_label(&spec.id).to_string()
                    };
                    let got: Vec<(LyricCandidate, Handle)> = if spec.kind == "custom" {
                        match spec.custom.as_ref() {
                            Some(cfg) => {
                                custom_candidates(&spec.id, &label, cfg, &t, &a, duration)
                            }
                            None => Vec::new(),
                        }
                    } else {
                        match spec.id.as_str() {
                            SRC_NETEASE => netease_candidates(&t, &a, duration),
                            SRC_LRCLIB => lrclib_candidates(&t, &a, duration),
                            SRC_LRCCX => lrccx_candidates(&t, &a, duration),
                            _ => Vec::new(),
                        }
                    };
                    log_source(&label, &got, t0);
                    got
                }),
            ));
        }

        for (i, handle) in jobs {
            if let Ok(got) = handle.join() {
                parts.push((i, got));
            }
        }
    });

    // 按优先级顺序摊平：前端看的是"这一份清单"，顺序稳定看着才不跳
    parts.sort_by_key(|(i, _)| *i);
    let mut cands = Vec::new();
    let mut handles = Vec::new();
    for (_, got) in parts {
        for (c, h) in got {
            cands.push(c);
            handles.push(h);
        }
    }

    // 同一个源常把同一首歌返回多条（不同专辑 / 不同 id），`candidate_id` 完全一样。
    // 画出来就是两行一模一样的候选，点哪条也分不清。按 id 去重留第一条 ——
    // 各源内部已按分数降序，第一条就是最好的那条。
    let mut seen = std::collections::HashSet::new();
    let mut dc = Vec::with_capacity(cands.len());
    let mut dh = Vec::with_capacity(cands.len());
    for (c, h) in cands.into_iter().zip(handles) {
        if seen.insert(candidate_id(&c)) {
            dc.push(c);
            dh.push(h);
        }
    }
    (dc, dh)
}

// ---------------------------------------------------------------- 本地词源

/// 递归收集 `.lrc`，深度和总数都设上限：用户可能直接选中 Music 根目录。
fn walk_lrc(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    const MAX_DEPTH: usize = 4;
    const MAX_FILES: usize = 8000;
    if depth > MAX_DEPTH || out.len() >= MAX_FILES {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        if out.len() >= MAX_FILES {
            return;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            walk_lrc(&path, depth + 1, out);
        } else if ft.is_file()
            && path
                .extension()
                .map(|e| e.eq_ignore_ascii_case("lrc"))
                .unwrap_or(false)
        {
            out.push(path);
        }
    }
}

/// 从文件名推曲名和歌手。常见两种命名：「歌名 - 歌手」「歌手 - 歌名」。
/// 分不清就整串当歌名，交给打分去处理（歌手不匹配会压到 45 分）。
fn split_name(stem: &str) -> (String, String) {
    for sep in [" - ", " – ", " — ", "-"] {
        if let Some((a, b)) = stem.split_once(sep) {
            let a = a.trim();
            let b = b.trim();
            if !a.is_empty() && !b.is_empty() {
                return (a.to_string(), b.to_string());
            }
        }
    }
    (stem.trim().to_string(), String::new())
}

/// 扫一个文件夹里的 .lrc，按文件名打分。
fn local_candidates(
    source_id: &str,
    dir: &str,
    title: &str,
    artist: &str,
    duration: f64,
) -> Vec<(LyricCandidate, Handle)> {
    if dir.trim().is_empty() {
        return Vec::new();
    }
    let root = Path::new(dir);
    if !root.is_dir() {
        return Vec::new();
    }
    let label = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "本地".into());

    let mut files = Vec::new();
    walk_lrc(root, 0, &mut files);

    let mut out: Vec<(LyricCandidate, Handle)> = Vec::new();
    for path in files {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let (n1, n2) = split_name(&stem);
        // 本地文件一定有内容、也算"有时间轴"：具体有没有时间码由 sanitize 判。
        // 命名两种都常见（「歌名 - 歌手」/「歌手 - 歌名」），两种解释都打一次分取高的。
        let s1 = unified_score(title, artist, duration, &n1, &n2, 0.0, true);
        let s2 = if n2.is_empty() {
            f64::NEG_INFINITY
        } else {
            unified_score(title, artist, duration, &n2, &n1, 0.0, true)
        };
        let (ct, ca, score) = if s2 > s1 {
            (n2, n1, s2)
        } else {
            (n1, n2, s1)
        };
        if score < MIN_SCORE {
            continue;
        }
        out.push((
            LyricCandidate {
                source: label.clone(),
                // 每个本地文件夹是列表里独立的一项，id 必须用它自己的（`local:<ts>`），
                // 否则按优先级排序时所有本地源都被当成同一个、而且对不上号
                source_id: source_id.to_string(),
                title: ct.clone(),
                artist: ca.clone(),
                duration: 0.0,
                synced: true,
                score,
                chosen: false,
            },
            Handle::Local {
                path: path.clone(),
                title: ct,
                artist: ca,
                source: label.clone(),
            },
        ));
    }

    out.sort_by(|a, b| {
        b.0.score
            .partial_cmp(&a.0.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out.truncate(20);
    out
}

fn log_source(label: &str, got: &[(LyricCandidate, Handle)], t0: Instant) {
    let best = got
        .iter()
        .map(|(c, _)| c.score)
        .fold(f64::NEG_INFINITY, f64::max);
    if got.is_empty() {
        crate::logbuf::info(&format!(
            "歌词源 {}：0 条候选（{}ms）",
            label,
            t0.elapsed().as_millis()
        ));
        return;
    }
    let top = got
        .iter()
        .max_by(|a, b| {
            a.0.score
                .partial_cmp(&b.0.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(c, _)| c)
        .unwrap();
    crate::logbuf::info(&format!(
        "歌词源 {}：{} 条候选，最佳 {} 分（{} / {} / {}s / {}）（{}ms）",
        label,
        got.len(),
        best as i64,
        top.title,
        top.artist,
        top.duration.round() as i64,
        if top.synced { "有时间轴" } else { "无时间轴" },
        t0.elapsed().as_millis()
    ));
}

// ---------------------------------------------------------------- 网易云

#[derive(Deserialize)]
struct NeSearch {
    result: Option<NeResult>,
}

#[derive(Deserialize)]
struct NeResult {
    songs: Option<Vec<NeSong>>,
}

#[derive(Deserialize)]
struct NeSong {
    id: i64,
    name: String,
    #[serde(default)]
    duration: f64,
    /// cloudsearch 接口里时长叫 `dt`，单位毫秒
    #[serde(default)]
    dt: f64,
    #[serde(default)]
    artists: Vec<NeArtist>,
    #[serde(default)]
    ar: Vec<NeArtist>,
}

#[derive(Deserialize)]
struct NeArtist {
    name: String,
}

#[derive(Deserialize)]
struct NeLyric {
    lrc: Option<NeText>,
    tlyric: Option<NeText>,
    yrc: Option<NeText>,
}

#[derive(Deserialize)]
struct NeText {
    #[serde(default)]
    lyric: String,
}

/// 打一次搜索请求。返回 None = 这次没成功（网络 / 被限流 / 解析失败），
/// 空 Vec = 服务端明确说没有结果 —— 两者必须分开，否则限流会被当成"搜不到"。
fn netease_search(url: &str) -> Option<Vec<NeSong>> {
    let body = http_get(url, Some("https://music.163.com/"))?;
    let raw: serde_json::Value = serde_json::from_str(&body).ok()?;
    let code = raw.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
    if code != 200 {
        crate::logbuf::warn(&format!(
            "网易云搜索 code={code}：{}",
            raw.get("msg").and_then(|m| m.as_str()).unwrap_or("无说明")
        ));
        return None;
    }
    let parsed: NeSearch = serde_json::from_value(raw).ok()?;
    Some(parsed.result.and_then(|r| r.songs).unwrap_or_default())
}

/// 搜索歌曲，新旧两个接口依次试。
///
/// `/api/search/get/web` 只要被高频调用就开始整体返回
/// `{"code":405,"msg":"操作频繁，请稍候再试"}`，而且限流窗口能持续十几分钟：
/// 快速切歌时正好把它打满，表现就是"这首怎么都搜不到，手动搜也一样"。
/// `cloudsearch/pc` 是网易云网页端自己用的那个，配额宽松得多 ——
/// 实测同一个词前者 405、后者正常返回 20 条。
fn netease_songs(q: &str) -> Vec<NeSong> {
    let cloud = format!("https://music.163.com/api/cloudsearch/pc?s={q}&type=1&offset=0&limit=20");
    if let Some(songs) = netease_search(&cloud) {
        return songs;
    }
    let legacy = format!("https://music.163.com/api/search/get?s={q}&type=1&offset=0&limit=20");
    netease_search(&legacy).unwrap_or_default()
}

fn netease_candidates(
    title: &str,
    artist: &str,
    duration: f64,
) -> Vec<(LyricCandidate, Handle)> {
    let q = encode(&format!("{title} {artist}"));
    let songs = netease_songs(&q);
    if songs.is_empty() {
        crate::logbuf::info(&format!("网易云搜索没有结果：{title} - {artist}"));
        return Vec::new();
    }

    songs
        .iter()
        .map(|s| {
            let artists = if s.artists.is_empty() { &s.ar } else { &s.artists };
            let joined = artists
                .iter()
                .map(|a| a.name.clone())
                .collect::<Vec<_>>()
                .join("/");
            // 老接口给 duration（秒），cloudsearch 给 dt（毫秒）
            let dur = if s.duration > 0.0 {
                s.duration
            } else {
                s.dt / 1000.0
            };
            // 网易云的搜索接口不告诉我们"这首歌有没有歌词"，先按有处理：
            // 真取不到时 sanitize 会拒，take_lyric 再退下一条。
            let score = unified_score(title, artist, duration, &s.name, &joined, dur, true);
            (
                LyricCandidate {
                    source: source_label(SRC_NETEASE).into(),
                    source_id: SRC_NETEASE.into(),
                    title: s.name.clone(),
                    artist: joined.clone(),
                    duration: dur,
                    synced: true,
                    score,
                    chosen: false,
                },
                Handle::Netease {
                    id: s.id,
                    title: s.name.clone(),
                    artist: joined.clone(),
                },
            )
        })
        .collect()
}

/// 按网易云歌曲 ID 直接取原生歌词（不经过插件，供网易云增强接管时兜底）。
pub(crate) fn fetch_netease_by_id(id: &str) -> Option<LyricResult> {
    let idn: i64 = id.trim().parse().ok()?;
    netease_lyric(idn, "", "")
}

fn netease_lyric(id: i64, title: &str, artist: &str) -> Option<LyricResult> {
    let lyric_url = format!(
        "https://music.163.com/api/song/lyric?id={id}&lv=-1&kv=-1&tv=-1&yv=-1&ytv=-1&yrv=-1"
    );
    let body = http_get(&lyric_url, Some("https://music.163.com/"))?;
    let parsed: NeLyric = serde_json::from_str(&body).ok()?;

    let raw_lrc = parsed.lrc.map(|x| x.lyric).unwrap_or_default();
    let raw_yrc = parsed.yrc.map(|x| x.lyric).unwrap_or_default();
    let trans = parsed.tlyric.map(|x| x.lyric).unwrap_or_default();

    let lrc = sanitize(&raw_lrc);
    let yrc = sanitize(&raw_yrc);
    if lrc.is_none() && yrc.is_none() {
        return None;
    }

    Some(LyricResult {
        lrc: lrc.unwrap_or_default(),
        trans,
        yrc: yrc.unwrap_or_default(),
        source: source_label(SRC_NETEASE).into(),
        source_id: SRC_NETEASE.into(),
        matched_title: title.to_string(),
        matched_artist: artist.to_string(),
    })
}

// ---------------------------------------------------------------- lrclib

#[derive(Clone, Debug, Deserialize)]
struct LrItem {
    #[serde(default, rename = "trackName")]
    track_name: String,
    #[serde(default, rename = "artistName")]
    artist_name: String,
    #[serde(default)]
    duration: f64,
    #[serde(default, rename = "syncedLyrics")]
    synced: Option<String>,
    #[serde(default, rename = "plainLyrics")]
    plain: Option<String>,
}

fn lrclib_candidates(
    title: &str,
    artist: &str,
    duration: f64,
) -> Vec<(LyricCandidate, Handle)> {
    // 注意：这里**不带** duration 参数。
    // lrclib 的 duration 是硬过滤，SMTC 报试听片段（60s）时会把整首正版全滤掉，
    // 一条都搜不出来 —— 时长该用来排序，不该用来筛。
    let mut url = format!(
        "https://lrclib.net/api/search?track_name={}&artist_name={}",
        encode(title),
        encode(artist)
    );
    let mut items = lrclib_fetch(&url);

    // 歌手名写法差异很大（周杰伦 / Jay Chou / 周杰倫），精确查不到就退全文搜索
    if items.is_empty() {
        url = format!(
            "https://lrclib.net/api/search?q={}",
            encode(&format!("{title} {artist}"))
        );
        items = lrclib_fetch(&url);
    }

    items
        .into_iter()
        .filter(|i| i.synced.is_some() || i.plain.is_some())
        .map(|i| {
            let synced = i.synced.is_some();
            let score = unified_score(
                title,
                artist,
                duration,
                &i.track_name,
                &i.artist_name,
                i.duration,
                synced,
            );
            (
                LyricCandidate {
                    source: source_label(SRC_LRCLIB).into(),
                    source_id: SRC_LRCLIB.into(),
                    title: i.track_name.clone(),
                    artist: i.artist_name.clone(),
                    duration: i.duration,
                    synced,
                    score,
                    chosen: false,
                },
                Handle::Lrclib(i),
            )
        })
        .collect()
}

fn lrclib_fetch(url: &str) -> Vec<LrItem> {
    let Some(body) = http_get_with_ua(url, None, UA_LRCLIB) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<LrItem>>(&body).unwrap_or_default()
}

fn lrclib_lyric(item: &LrItem) -> Option<LyricResult> {
    let raw = item.synced.clone().or_else(|| item.plain.clone())?;
    let lrc = sanitize(&raw)?;
    Some(LyricResult {
        lrc,
        trans: String::new(),
        yrc: String::new(),
        source: source_label(SRC_LRCLIB).into(),
        source_id: SRC_LRCLIB.into(),
        matched_title: item.track_name.clone(),
        matched_artist: item.artist_name.clone(),
    })
}

// ---------------------------------------------------------------- lrc.cx

/// lrc.cx 是 LrcApi 的公开实例，背后走酷狗曲库。
///
/// 好处是只要「歌名 + 歌手」，不吃时长，能捞到网易云/LRCLIB 都没有的中文歌；
/// 代价是个人维护的公开实例，说不准哪天限流或关停，所以只当兜底用。
/// 它返回的是纯文本 LRC，还带 `[Verse]` / `[Chorus]` 段落标签（sanitize 会丢掉）。
/// lrc.cx（LrcApi 公开实例，背后是 Apple Music / 酷狗曲库）的搜索结果。
#[derive(Deserialize)]
struct LrcCxItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    duration: Option<f64>,
    /// 多数条目直接带整份 LRC；没有的要再请求一次，这里一律当没有
    #[serde(default)]
    lrc: Option<String>,
}

/// 搜 lrc.cx 的候选。
///
/// **必须用 `/jsonapi` 这个搜索接口**：它会返回十来条带曲名/歌手/时长的结果。
/// 老的 `/lyrics?title=` 是"模糊匹配直接给一首"，既没有曲名也没有歌手，
/// 歌名没打全时它会固定返回一首毫不相干的歌，还被我们当成用户搜的那首显示出来
/// （下载页里那条"曲名=用户输入、歌手未知"的假结果就是这么来的）。
fn lrccx_candidates(
    title: &str,
    artist: &str,
    duration: f64,
) -> Vec<(LyricCandidate, Handle)> {
    let mut url = format!("https://api.lrc.cx/jsonapi?title={}", encode(title));
    if !artist.trim().is_empty() {
        url.push_str(&format!("&artist={}", encode(artist)));
    }
    let Some(body) = http_get(&url, None) else {
        return Vec::new();
    };
    let Ok(items) = serde_json::from_str::<Vec<LrcCxItem>>(&body) else {
        return Vec::new();
    };

    let mut out: Vec<(LyricCandidate, Handle)> = Vec::new();
    for it in items {
        let Some(raw) = it.lrc.as_deref().filter(|x| !x.trim().is_empty()) else {
            continue;
        };
        let Some(lrc) = sanitize(raw) else {
            continue;
        };
        let synced = lrc.lines().any(is_time_tag);
        let dur = it.duration.unwrap_or(0.0);
        let score = unified_score(title, artist, duration, &it.title, &it.artist, dur, synced);
        if score < MIN_SCORE {
            continue;
        }
        out.push((
            LyricCandidate {
                source: source_label(SRC_LRCCX).into(),
                source_id: SRC_LRCCX.into(),
                title: it.title.clone(),
                artist: it.artist.clone(),
                duration: dur,
                synced,
                score,
                chosen: false,
            },
            Handle::Lrccx {
                lrc,
                title: it.title,
                artist: it.artist,
            },
        ));
    }
    out.sort_by(|a, b| {
        b.0.score
            .partial_cmp(&a.0.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

// ---------------------------------------------------------------- 取歌词

fn take_lyric(handle: &Handle) -> Option<LyricResult> {
    match handle {
        Handle::Netease { id, title, artist } => netease_lyric(*id, title, artist),
        Handle::Lrclib(item) => lrclib_lyric(item),
        Handle::Lrccx { lrc, title, artist } => Some(LyricResult {
            lrc: lrc.clone(),
            trans: String::new(),
            yrc: String::new(),
            source: source_label(SRC_LRCCX).into(),
            source_id: SRC_LRCCX.into(),
            matched_title: title.clone(),
            matched_artist: artist.clone(),
        }),
        Handle::Custom {
            cfg,
            id,
            title,
            artist,
            source,
            source_id,
        } => match crate::custom_source::lyric_for(cfg, id) {
            Ok((lrc, _)) => Some(LyricResult {
                lrc,
                trans: String::new(),
                yrc: String::new(),
                source: source.clone(),
                source_id: source_id.clone(),
                matched_title: title.clone(),
                matched_artist: artist.clone(),
            }),
            Err(e) => {
                crate::logbuf::warn(&format!(
                    "自定义词源 {source} 取歌词失败（{}）：{}",
                    e.stage, e.message
                ));
                None
            }
        },
        Handle::Local {
            path,
            title,
            artist,
            source,
        } => {
            // 本地文件多半是 UTF-8，但早年从 QQ / 千千静听下来的 lrc 常是 GBK，
            // 直接按 UTF-8 读会整篇乱码，所以解不出来就按 GBK 再试一次。
            let lrc = sanitize(&read_text(path)?)?;
            Some(LyricResult {
                lrc,
                trans: String::new(),
                yrc: String::new(),
                source: source.clone(),
                source_id: SRC_LOCAL.into(),
                matched_title: title.clone(),
                matched_artist: artist.clone(),
            })
        }
    }
}

/// 读文本：先按 UTF-8，失败再按 GBK 转。
fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if let Ok(s) = String::from_utf8(bytes.clone()) {
        return Some(s);
    }
    #[cfg(windows)]
    {
        if let Some(s) = gbk_to_string(&bytes) {
            return Some(s);
        }
    }
    Some(String::from_utf8_lossy(&bytes).to_string())
}

/// GBK(936) -> UTF-8。用来读老歌词文件，别的地方用不上。
#[cfg(windows)]
pub(crate) fn gbk_to_string(bytes: &[u8]) -> Option<String> {
    use windows::Win32::Globalization::{MultiByteToWideChar, WideCharToMultiByte, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
    const CP_GBK: u32 = 936;
    const CP_UTF8: u32 = 65001;

    let wide_len = unsafe { MultiByteToWideChar(CP_GBK, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None) };
    if wide_len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; wide_len as usize];
    let got = unsafe {
        MultiByteToWideChar(
            CP_GBK,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut wide),
        )
    };
    if got <= 0 {
        return None;
    }
    wide.truncate(got as usize);
    let utf8_len = unsafe { WideCharToMultiByte(CP_UTF8, 0, &wide, None, None, None) };
    if utf8_len <= 0 {
        return None;
    }
    let mut buf = vec![0u8; utf8_len as usize];
    let n = unsafe { WideCharToMultiByte(CP_UTF8, 0, &wide, Some(&mut buf), None, None) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok()
}

// ---------------------------------------------------------------- 打分

/// 三个源共用的评分规则。
///
/// - 歌名完全相同 +60，互相包含 +34
/// - 歌手匹配 +26。**歌手完全不匹配时把总分压到 45** —— 网易云没版权时搜出来的
///   全是「XX（Cover）」「阿杰」这种蹭名条目，`norm()` 剥掉括号后它们能拿歌名满分，
///   只有歌手这一项能压住
/// - 时长只在双方都 ≥ 90 秒时参与：±2s +24、±6s +10、差超过 25s 扣 15。
///   SMTC 报试听片段（60s）时整个时长维度失效，不能拿它去扣正版的分
/// - 没有时间轴的候选 -40：桌面歌词要的是能对齐的 LRC，纯文本等于没有
pub(crate) fn unified_score(
    target_title: &str,
    target_artist: &str,
    target_dur: f64,
    cand_title: &str,
    cand_artist: &str,
    cand_dur: f64,
    synced: bool,
) -> f64 {
    let mut score = 0.0;

    let name = norm(cand_title);
    let target = norm(target_title);
    if !target.is_empty() && !name.is_empty() {
        if name == target {
            score += 60.0;
        } else if name.contains(&target) {
            // 候选名比查询长：用户没打全（"晴天" → "晴天(Live版)"），正常
            score += 34.0;
        } else if target.contains(&name) {
            // 反过来：候选只是查询里的一小段，多半是另一首歌。
            // 查"奥黛塔，快去陪我堆个雪人吧"却捞到《雪人》就是这么来的 ——
            // 短到不足查询一半时只算弱匹配，交给 MIN_SCORE 丢掉。
            let n = name.chars().count();
            let t = target.chars().count();
            score += if n * 2 >= t { 34.0 } else { 15.0 };
        }
    }

    let artist_ok = artist_hit(target_artist, cand_artist);
    if artist_ok {
        score += 26.0;
    }

    if target_dur >= 90.0 && cand_dur >= 90.0 {
        let diff = (cand_dur - target_dur).abs();
        if diff <= 2.0 {
            score += 24.0;
        } else if diff <= 6.0 {
            score += 10.0;
        } else if diff > 25.0 {
            score -= 15.0;
        }
    }

    if !synced {
        score -= 40.0;
    }

    if !artist_ok && score > 45.0 {
        score = 45.0;
    }
    score
}

fn artist_hit(target: &str, cand: &str) -> bool {
    let t = norm(target);
    let c = norm(cand);
    // 太短的串（"杰"、"Jay"）做包含判断会误伤，长度不够就当不匹配
    if t.chars().count() < 2 || c.chars().count() < 2 {
        return false;
    }
    c.contains(&t) || t.contains(&c)
}

/// 去掉制作人名单、过滤"暂无歌词"这类占位文本。
/// 只剩不到两句就认为没拿到真歌词。
pub(crate) fn sanitize(raw: &str) -> Option<String> {
    const PLACEHOLDER: [&str; 5] = [
        "暂无歌词",
        "纯音乐",
        "没有歌词",
        "此歌曲为没有填词",
        "instrumental",
    ];
    const CREDITS: [&str; 19] = [
        "作词", "作曲", "编曲", "制作人", "监制", "混音", "录音", "母带", "吉他", "贝斯", "鼓",
        "和声", "配唱", "统筹", "策划", "出品", "发行", "OP", "SP",
    ];

    let mut out = Vec::new();
    let mut timed = 0;

    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if PLACEHOLDER.iter().any(|p| t.contains(p)) {
            continue;
        }

        // `[Verse]` / `[Chorus]` 这种段落标签既不是歌词也不是时间行，整行丢掉。
        // lrc.cx（酷狗镜像）返回的 LRC 会带这些。
        //
        // 逐字歌词（YRC）的行头是 `[开始ms,时长ms]`，**不是** `[mm:ss.xx]`。
        // 以前这里只认后者，于是网易云返回的 yrc 整篇被当成"非时间行"扔光，
        // 逐字高亮永远没有数据 —— 看起来就像"这功能大半时候不生效"。
        if t.starts_with('[') && !is_time_tag(t) && !is_yrc_line(t) {
            continue;
        }

        let yrc = is_yrc_line(t);
        // 逐字行的正文前面还挂着 `(开始,时长,0)`，得先剥掉才能认出"作词 : 某某"
        let raw_body = t.split(']').last().unwrap_or("").trim();
        let body = if yrc {
            strip_yrc_words(raw_body)
        } else {
            raw_body.to_string()
        };
        let body = body.trim();

        // 逐字稿里有一批 `[0,0](0,0,0)` 的空行，留着会变成词板上的空白句
        if yrc && body.is_empty() {
            continue;
        }

        let is_credit = CREDITS
            .iter()
            .any(|c| body.starts_with(c) && (body.contains(':') || body.contains('：')));

        if is_credit {
            continue;
        }
        if (is_time_tag(t) || yrc) && !body.is_empty() {
            timed += 1;
        }
        out.push(t.to_string());
    }

    if timed < 2 {
        None
    } else {
        Some(out.join("\n"))
    }
}

/// 去掉 YRC 正文里的 `(开始ms,时长ms,0)` 标记，只留字面。
fn strip_yrc_words(body: &str) -> String {
    let mut text = String::new();
    let mut tail = body;
    while let Some(i) = tail.find('(') {
        match tail[i..].find(')') {
            Some(j) => {
                text.push_str(&tail[..i]);
                tail = &tail[i + j + 1..];
            }
            None => break,
        }
    }
    text.push_str(tail);
    text
}

/// 是不是逐字歌词（YRC）的行头：`[开始ms,时长ms]`。
fn is_yrc_line(t: &str) -> bool {
    let Some(rest) = t.strip_prefix('[') else {
        return false;
    };
    let Some(end) = rest.find(']') else {
        return false;
    };
    let inner = &rest[..end];
    let mut parts = inner.split(',');
    let (Some(a), Some(b)) = (parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    !a.is_empty()
        && !b.is_empty()
        && a.chars().all(|c| c.is_ascii_digit())
        && b.chars().all(|c| c.is_ascii_digit())
}

/// 是不是 `[mm:ss.xx]` 形式的时间标签
fn is_time_tag(t: &str) -> bool {
    let Some(rest) = t.strip_prefix('[') else {
        return false;
    };
    let Some(end) = rest.find(']') else {
        return false;
    };
    let inner = &rest[..end];
    let mut parts = inner.split(':');
    let (Some(m), Some(s)) = (parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let m_ok = !m.is_empty() && m.chars().all(|c| c.is_ascii_digit());
    let s_ok = !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.');
    m_ok && s_ok
}

// ---------------------------------------------------------------- 工具

/// DNS 解析结果缓存：`host -> (IP 列表, 取到的时间)`。
///
/// 系统 DNS 一旦抽风（运营商 DNS 超时、hosts 没写、Windows 报了 11001/11002），
/// 每次搜索都要重新失败一遍，一次就是 3~5 秒。缓存住成功的结果，TTL 10 分钟；
/// 失败也记 30 秒，免得分源并发时同一首歌连打十几次。
static DNS_CACHE: Mutex<Option<std::collections::HashMap<String, (Vec<std::net::IpAddr>, Instant)>>> =
    Mutex::new(None);

fn dns_cache_get(host: &str) -> Option<Vec<std::net::IpAddr>> {
    let g = DNS_CACHE.lock().ok()?;
    let map = g.as_ref()?;
    let (ips, at) = map.get(host)?;
    let ttl = if ips.is_empty() { 30 } else { 600 };
    if at.elapsed().as_secs() >= ttl {
        return None;
    }
    Some(ips.clone())
}

fn dns_cache_put(host: &str, ips: &[std::net::IpAddr]) {
    let Ok(mut g) = DNS_CACHE.lock() else { return };
    let map = g.get_or_insert_with(Default::default);
    // 表自己也会长：超过 64 个域名就整表清掉，省得跟着运行时长无限涨
    if map.len() > 64 {
        map.clear();
    }
    map.insert(host.to_string(), (ips.to_vec(), Instant::now()));
}

/// 系统 DNS 挂了之后的兜底查询，三个端点都是**按 IP 直连**，本身不需要 DNS。
///
/// 顺序有讲究：DNSPod 的 `d?dn=` 是**明文 HTTP 纯文本**，不涉及按 IP 握手 TLS，
/// 在"系统 DNS 解析不出来"这种机器上最稳（实测 AliDNS 的 IP 端点会卡在
/// schannel/SNI 上直接握手失败）。后两个 JSON 端点留作备选，能通的地方更快。
fn fallback_lookup(host: &str) -> Vec<std::net::IpAddr> {
    let parse_v4 = |list: Vec<&str>| -> Vec<std::net::IpAddr> {
        list.into_iter()
            .filter_map(|t| t.trim().parse::<std::net::Ipv4Addr>().ok())
            .map(std::net::IpAddr::V4)
            .collect()
    };

    // 1) DNSPod：纯文本，分号分隔
    let plain = format!("http://119.29.29.29/d?dn={host}&type=a");
    if let Ok(resp) = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(3))
        .timeout(Duration::from_secs(4))
        .build()
        .get(&plain)
        .set("User-Agent", UA)
        .call()
    {
        if let Ok(body) = resp.into_string() {
            let ips = parse_v4(body.split(';').collect());
            if !ips.is_empty() {
                crate::logbuf::info(&format!(
                    "DNS：系统解析 {host} 失败，兜底取到 {} 个地址",
                    ips.len()
                ));
                return ips;
            }
        }
    }

    // 2) / 3) DoH JSON（阿里 / Cloudflare）
    let endpoints = [
        format!("https://223.5.5.5/resolve?name={host}&type=A"),
        format!("https://1.1.1.1/dns-query?name={host}&type=A"),
    ];
    for url in endpoints {
        let Ok(resp) = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout(Duration::from_secs(4))
            .build()
            .get(&url)
            .set("Accept", "application/dns-json")
            .set("User-Agent", UA)
            .call()
        else {
            continue;
        };
        let Ok(body) = resp.into_string() else { continue };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) else {
            continue;
        };
        let mut data: Vec<&str> = Vec::new();
        if let Some(ans) = json.get("Answer").and_then(|a| a.as_array()) {
            for it in ans {
                if it.get("type").and_then(|t| t.as_u64()) != Some(1) {
                    continue;
                }
                if let Some(d) = it.get("data").and_then(|d| d.as_str()) {
                    data.push(d);
                }
            }
        }
        let ips = parse_v4(data);
        if !ips.is_empty() {
            crate::logbuf::info(&format!(
                "DNS：系统解析 {host} 失败，DoH 取到 {} 个地址",
                ips.len()
            ));
            return ips;
        }
    }
    Vec::new()
}

/// 给 ureq 用的解析器：先系统，失败再走兜底查询。
fn resolve_host(netloc: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
    use std::net::ToSocketAddrs;

    if let Ok(iter) = netloc.to_socket_addrs() {
        let list: Vec<std::net::SocketAddr> = iter.collect();
        if !list.is_empty() {
            return Ok(list);
        }
    }

    let (host, port) = match netloc.rsplit_once(':') {
        Some((h, p)) => (h.trim_matches(['[', ']']), p.parse::<u16>().unwrap_or(443)),
        None => (netloc, 443u16),
    };
    // 字面量 IP 不需要查（DoH 端点自己就是这种）
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "unreachable",
        ));
    }

    if let Some(ips) = dns_cache_get(host) {
        if ips.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("DNS 解析失败：{host}"),
            ));
        }
        return Ok(ips
            .into_iter()
            .map(|ip| std::net::SocketAddr::new(ip, port))
            .collect());
    }

    let ips = fallback_lookup(host);
    dns_cache_put(host, &ips);
    if ips.is_empty() {
        crate::logbuf::warn(&format!("DNS：{host} 系统与 DoH 都没解析出来"));
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("DNS 解析失败：{host}"),
        ));
    }
    Ok(ips
        .into_iter()
        .map(|ip| std::net::SocketAddr::new(ip, port))
        .collect())
}

/// 带 DNS 兜底的 ureq agent（自定义源等地方复用）。
pub(crate) fn build_agent(connect: Duration, total: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(connect)
        .timeout(total)
        .resolver(resolve_host)
        .build()
}

fn http_get(url: &str, referer: Option<&str>) -> Option<String> {
    http_get_with_ua(url, referer, UA)
}

fn http_get_with_ua(url: &str, referer: Option<&str>, ua: &str) -> Option<String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(9))
        .resolver(resolve_host)
        .build();

    let mut req = agent
        .get(url)
        .set("User-Agent", ua)
        .set("Accept", "application/json, text/plain, */*")
        .set("Accept-Language", "zh-CN,zh;q=0.9");
    if let Some(r) = referer {
        req = req.set("Referer", r);
    }

    match req.call() {
        Ok(resp) => {
            let code = resp.status();
            let body = resp.into_string().ok();
            if code != 200 {
                crate::logbuf::warn(&format!("歌词接口 HTTP {code}：{url}"));
            }
            body
        }
        Err(err) => {
            // 网络失败在用户看来就是"这首没歌词"，日志里得能看出是网络还是没匹配到
            crate::logbuf::warn(&format!("歌词接口请求失败：{url} → {err}"));
            None
        }
    }
}

/// 归一化：小写、去掉括号内容和所有标点空白，只留下正文用于比对
fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0i32;
    for ch in s.chars() {
        match ch {
            '(' | '（' | '[' | '【' => {
                depth += 1;
                continue;
            }
            ')' | '）' | ']' | '】' => {
                depth -= 1;
                continue;
            }
            _ => {}
        }
        if depth > 0 {
            continue;
        }
        if ch.is_alphanumeric() {
            for c in ch.to_lowercase() {
                out.push(c);
            }
        }
    }
    out
}

pub(crate) fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// 缓存 key 里带上词源偏好和匹配算法版本：
/// - 偏好：手动切到 LRCLIB 时不该读到自动模式缓存的网易云结果
/// - 版本：改了打分规则，旧结果自动作废，用户不用手动清缓存
fn cache_key(title: &str, artist: &str, prefer: &str, pick: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let seed = format!(
        "{}\u{1}{}\u{1}{}\u{1}{}\u{1}v{}",
        norm(title),
        norm(artist),
        prefer,
        pick,
        MATCH_VERSION
    );
    for b in seed.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{h:016x}")
}

fn cache_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let base = PathBuf::from(std::env::var("APPDATA").ok()?);
        // 和 settings.json 同一个应用目录，卸载时删一个文件夹就干净
        let dir = base.join("com.yuluo.lyricsfloat").join("lyrics");
        // 改名（歌词板 -> LyricsFloat）后缓存目录也换了：老目录还在就整体搬过来，
        // 用户不用重新联网拉一遍歌词。
        if !dir.exists() {
            let old = base.join("lyric-board").join("lyrics");
            if old.is_dir() {
                let _ = fs::create_dir_all(dir.parent().unwrap_or(&dir));
                let _ = fs::rename(&old, &dir);
            }
        }
        fs::create_dir_all(&dir).ok()?;
        Some(dir)
    })
    .clone()
}

fn read_cache(key: &str) -> Option<LyricResult> {
    let path = cache_dir()?.join(format!("{key}.json"));
    let text = fs::read_to_string(&path).ok()?;
    // 命中就当"最近用过"：偶尔把文件时间推一下，缓存上限按时间淘汰时
    // 才不会把常听的歌当成最旧的删掉。Windows 默认不更新访问时间，
    // 所以这里自己续期，且只在这份已经放了半天以上时才写。
    touch_cache(&path);
    serde_json::from_str(&text).ok()
}

/// 缓存文件的修改时间超过这个间隔就续期（12 小时）
const TOUCH_AFTER: std::time::Duration = std::time::Duration::from_secs(12 * 3600);

fn touch_cache(path: &std::path::Path) {
    let Ok(meta) = fs::metadata(path) else { return };
    let Ok(modified) = meta.modified() else { return };
    match std::time::SystemTime::now().duration_since(modified) {
        Ok(age) if age < TOUCH_AFTER => {}
        _ => {
            // 不改内容，只把时间戳挪到"现在"
            if let Ok(f) = fs::OpenOptions::new().write(true).open(path) {
                let _ = f.set_modified(std::time::SystemTime::now());
            }
        }
    }
}

fn write_cache(key: &str, value: &LyricResult) {
    if let Some(dir) = cache_dir() {
        if let Ok(text) = serde_json::to_string(value) {
            // 词板窗口和设置窗口可能同时拉同一首歌，直接覆盖写会出现半截 JSON。
            // 先写临时文件再 rename，读到的永远是完整的一份。
            let tmp = dir.join(format!("{key}.json.tmp"));
            let dst = dir.join(format!("{key}.json"));
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, &dst);
                // 写完顺手按上限收一次：多出来的按时间从旧到新删
                prune_cache();
            }
        }
    }
}

/// 跟歌词缓存放在一起的"上次搜到的候选清单"。
///
/// 只存歌词的话，命中缓存时手上只有一个"当初选中的那一条"，想画出候选列表
/// 就得再联网搜一遍。快速切歌时每首都这么干，源那边很快就开始回空，
/// 于是候选列表"只有一条 / 一条都没有"——而明明手动搜同一首是有结果的。
/// 把清单一起存下来，命中缓存就能立刻原样铺开，联网只用来刷新。
#[derive(serde::Serialize, serde::Deserialize)]
struct CachedBoard {
    /// 这份清单是按哪套词源搜出来的。改了顺序或启停就是另一种问题，不能拿来用。
    prefer: String,
    items: Vec<LyricCandidate>,
}

fn board_cache_path(key: &str) -> Option<std::path::PathBuf> {
    let dir = cache_dir()?.join("cand");
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("{key}.json")))
}

fn write_board_cache(key: &str, prefer: &str, items: &[LyricCandidate]) {
    if items.is_empty() {
        return;
    }
    let Some(path) = board_cache_path(key) else { return };
    let payload = CachedBoard {
        prefer: prefer.to_string(),
        items: items.to_vec(),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

/// 读上次存下的候选清单。
///
/// 返回 `(清单, 是否同一套词源)`。**词源变了也把旧的给出去** —— 候选列表只是
/// 辅助显示，旧签名的一份总比"只有一条"强，后台补全会随后刷新成新词源的结果。
fn read_board_cache(key: &str, prefer: &str) -> Option<(Vec<LyricCandidate>, bool)> {
    let path = board_cache_path(key)?;
    let text = fs::read_to_string(&path).ok()?;
    let got: CachedBoard = serde_json::from_str(&text).ok()?;
    if got.items.is_empty() {
        return None;
    }
    Some((got.items, got.prefer == prefer))
}

/// 缓存上限（首）。0 = 不限制。
///
/// 值存在 settings.json 的 `lyric.cacheLimit`。为此读一遍设置文件是划算的：
/// 只有真的写到新歌词时才走这里，一次播放最多几次。
fn cache_limit() -> usize {
    crate::settings_io::read_settings()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("lyric")?.get("cacheLimit")?.as_u64())
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_CACHE_LIMIT)
}

/// 缓存上限的默认值：200 首
const DEFAULT_CACHE_LIMIT: usize = 200;

/// 盘点缓存目录：返回 (路径, 大小, 修改时间)，只算 `.json`
fn cache_entries_in(dir: &std::path::Path) -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().map(|x| x == "json") != Some(true) {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        let t = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        out.push((p, meta.len(), t));
    }
    out
}

fn cache_entries() -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
    cache_dir().map(|d| cache_entries_in(&d)).unwrap_or_default()
}

/// 超出上限就删最旧的，返回删掉几份。上限为 0（不限）时什么都不做。
fn prune_dir(dir: &std::path::Path, limit: usize) -> usize {
    if limit == 0 {
        return 0;
    }
    let mut files = cache_entries_in(dir);
    if files.len() <= limit {
        return 0;
    }
    files.sort_by_key(|(_, _, t)| *t);
    let mut removed = 0usize;
    for (p, _, _) in files.iter().take(files.len() - limit) {
        if fs::remove_file(p).is_ok() {
            removed += 1;
            // 候选清单跟着歌词一起淘汰，否则子目录会越堆越多
            if let Some(stem) = p.file_stem() {
                let _ = fs::remove_file(dir.join("cand").join(stem).with_extension("json"));
            }
        }
    }
    removed
}

fn prune_cache() {
    let Some(dir) = cache_dir() else { return };
    let limit = cache_limit();
    let removed = prune_dir(&dir, limit);
    if removed > 0 {
        crate::logbuf::info(&format!("歌词缓存超出上限 {limit} 首，清掉最旧的 {removed} 份"));
    }
}

/// 缓存占用（几首、多大）。设置页打开时问一次，不做实时刷新。
#[derive(Serialize)]
pub struct CacheInfo {
    pub files: usize,
    pub bytes: u64,
}

fn cache_info() -> CacheInfo {
    let files = cache_entries();
    CacheInfo {
        files: files.len(),
        bytes: files.iter().map(|(_, n, _)| *n).sum(),
    }
}

#[tauri::command]
pub fn lyric_cache_info() -> CacheInfo {
    cache_info()
}

/// 改了上限之后立刻收一次（把现有的多出来的先删掉），返回收完的占用。
///
/// 上限由前端直接传进来：设置落盘有 350ms 防抖，刚改完就 prune 的话
/// 从 settings.json 读到的还是旧值，什么都不会删。
#[tauri::command]
pub fn lyric_cache_prune(limit: Option<usize>) -> CacheInfo {
    if let Some(dir) = cache_dir() {
        let cap = limit.unwrap_or_else(cache_limit);
        let removed = prune_dir(&dir, cap);
        if removed > 0 {
            crate::logbuf::info(&format!("歌词缓存收到上限 {cap} 首，删掉最旧的 {removed} 份"));
        }
    }
    cache_info()
}

// ---------------------------------------------------------------- 清缓存

#[derive(Serialize)]
pub struct CacheClearResult {
    pub files: usize,
    pub bytes: u64,
    pub dir: String,
}

/// 清掉所有本地歌词缓存。下次播放会重新联网匹配。
#[tauri::command]
pub fn clear_lyric_cache() -> CacheClearResult {
    let mut out = CacheClearResult {
        files: 0,
        bytes: 0,
        dir: cache_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    };
    let Some(dir) = cache_dir() else {
        return out;
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            // 候选清单子目录：跟着歌词一起清掉，不单独计数
            if let Ok(inner) = fs::read_dir(&p) {
                for f in inner.flatten() {
                    let _ = fs::remove_file(f.path());
                }
            }
            let _ = fs::remove_dir(&p);
            continue;
        }
        let is_cache = p
            .extension()
            .map(|x| x == "json" || x == "tmp")
            .unwrap_or(false);
        if !is_cache {
            continue;
        }
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(&p).is_ok() {
            out.files += 1;
            out.bytes += size;
        }
    }
    crate::logbuf::info(&format!(
        "已清除歌词缓存：{} 个文件，{:.1} MB",
        out.files,
        out.bytes as f64 / 1048576.0
    ));
    out
}

// ---------------------------------------------------------------- 下载歌词

/// 下载用的一次搜索结果。和播放用的 `LAST_SEARCH` 分开：这里搜的是用户手输的
/// 歌名，不该影响词板上正在播的那首歌的候选清单。
static DL_SEARCH: Mutex<Option<(String, String, Vec<LyricCandidate>, Vec<Handle>)>> =
    Mutex::new(None);

/// 下载输出目录：exe 同级的 `歌词` 文件夹（不存在就建）。
pub fn out_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("歌词");
    // 只给出路径，不在这里建目录：没下载过歌词就不该凭空多出一个「歌词」文件夹。
    // 真正写文件前（save_lyric_file）才按需创建。
    Some(dir)
}

#[tauri::command]
pub fn lyric_out_dir() -> String {
    out_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

#[tauri::command]
pub fn open_lyric_out_dir() -> bool {
    let Some(dir) = out_dir() else {
        return false;
    };
    // 还没下载过歌词、文件夹不存在时不去新建，直接告诉前端打不开
    if !dir.is_dir() {
        return false;
    }
    crate::settings_io::open_in_explorer(&dir)
}

/// 只搜索、不写盘：给「下载」页列候选用。
///
/// 和播放走同一套 `collect` + `unified_score`，所以手输歌名搜出来的排序
/// 跟自动匹配时是一致的。
#[tauri::command]
pub async fn search_lyrics(
    title: String,
    artist: String,
    duration: f64,
    sources: Option<Vec<SourceSpec>>,
) -> Vec<LyricCandidate> {
    let sources = sources.unwrap_or_default();
    let t = title.trim().to_string();
    let a = artist.trim().to_string();
    if t.is_empty() {
        return Vec::new();
    }
    tauri::async_runtime::spawn_blocking(move || {
        let (cands, handles) = collect(&t, &a, duration, &sources);
        let sig = source_sig(&sources);
        if let Ok(mut g) = DL_SEARCH.lock() {
            *g = Some((track_key(&t, &a), sig.clone(), cands.clone(), handles));
        }
        let mut out: Vec<LyricCandidate> = cands
            .into_iter()
            .filter(|c| c.score >= MIN_SCORE)
            .collect();
        out.sort_by(|x, y| {
            y.score
                .partial_cmp(&x.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.truncate(12);
        // 这一批也存到「自动模式」的 key 下：用户多半是自动搜不到才来手动搜的，
        // 存下来之后下次自动取词命中缓存就能直接铺开候选，不用再赌网络。
        write_board_cache(&cache_key(&t, &a, &sig, ""), &sig, &out);
        // 搜的就是当前在播的这首：顺手发布到候选板。
        // 用户手动搜完切回「自动」，应该立刻看到这批结果，而不是重新等一轮补全。
        if crate::player::current_track() == track_key(&t, &a) {
            publish_candidates(&t, &a, &sig, &out, None, now_ms());
            crate::logbuf::info(&format!("手动搜索结果已同步到候选板：{t} - {a}（{} 条）", out.len()));
        }
        out
    })
    .await
    .unwrap_or_default()
}

/// 下载一条歌词到 `歌词` 文件夹，返回落盘路径。
///
/// `id` 是候选的 `candidate_id`；传空串表示"自己挑最好的一条"
/// （词板上的「下载当前歌词」走这条路）。
#[tauri::command]
pub async fn download_lyric(
    title: String,
    artist: String,
    duration: f64,
    sources: Option<Vec<SourceSpec>>,
    id: String,
    // 参数名不用 name_fmt：单成 fmt，免得前端 camelCase 映射出岔子
    fmt: String,
    // 手动匹配的关键词。给了就按它搜/查缓存，下的才是词板上正在放的那份
    query: Option<SearchQuery>,
) -> Result<String, String> {
    let sources = sources.unwrap_or_default();
    let t = title.trim().to_string();
    let a = artist.trim().to_string();
    if t.is_empty() {
        return Err("没有可下载的曲目".into());
    }
    // 搜索/缓存都用"实际用来搜的那组词"：手动匹配时是用户填的，否则就是原始标题
    let (qt, qa) = match &query {
        Some(q) if !q.title.trim().is_empty() => {
            (q.title.trim().to_string(), q.artist.trim().to_string())
        }
        _ => (t.clone(), a.clone()),
    };
    tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        let sig = source_sig(&sources);

        // 播放中的歌词多半已经在本地缓存里（词板刚取过），直接落盘，不用再联网。
        // 手动搜索不会走这里：搜索结果的 id 带具体候选，缓存 key 也对得上时同样能命中。
        if let Some(hit) = read_cache(&cache_key(&qt, &qa, &sig, &id)) {
            crate::logbuf::info(&format!("下载命中本地缓存：{qt} - {qa}"));
            return save_lyric_file(&hit, &fmt, &t, &a);
        }

        let tk = track_key(&qt, &qa);
        // 刚才搜过同一组关键词就直接用那批句柄，省掉一次重复搜索
        let reuse = DL_SEARCH
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .filter(|(rt, rs, _, _)| *rt == tk && *rs == sig);
        let (cands, handles) = match reuse {
            Some((_, _, c, h)) => (c, h),
            None => collect(&qt, &qa, duration, &sources),
        };

        let mut got: Option<LyricResult> = None;
        if id.is_empty() {
            // 没有指定候选：和播放用同一套规则 —— 词源优先级说的那句先试，
            // 不行再按分数从高到低
            let claim = claim_index(&cands, &sources);
            let mut order: Vec<usize> = claim.into_iter().collect();
            let mut rest: Vec<usize> = (0..cands.len()).filter(|i| !order.contains(i)).collect();
            rest.sort_by(|x, y| {
                cands[*y]
                    .score
                    .partial_cmp(&cands[*x].score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            order.extend(rest);
            for i in order {
                if let Some(r) = take_lyric(&handles[i]) {
                    got = Some(r);
                    break;
                }
            }
        } else {
            let pos = cands
                .iter()
                .position(|c| candidate_id(c) == id)
                .ok_or_else(|| "搜索结果里没有这一条，请重新搜索".to_string())?;
            got = take_lyric(&handles[pos]);
        }

        let r = got.ok_or_else(|| "这份歌词没有可用内容".to_string())?;
        save_lyric_file(&r, &fmt, &t, &a)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 落盘：`歌词/歌手 - 歌名.lrc`，返回绝对路径。
///
/// 逐字版本没有行级 LRC 时，退化成把 YRC 转成标准 LRC —— 下载出去的文件
/// 要能被别的播放器读，不能只有本软件看得懂。
fn save_lyric_file(
    r: &LyricResult,
    name_fmt: &str,
    qtitle: &str,
    qartist: &str,
) -> Result<String, String> {
    let text = if !r.lrc.trim().is_empty() {
        r.lrc.clone()
    } else {
        yrc_to_lrc(&r.yrc)
    };
    if text.trim().is_empty() {
        return Err("这份歌词没有可用内容".into());
    }
    let dir = out_dir().ok_or_else(|| "无法确定歌词文件夹".to_string())?;
    // 只有真正要下载歌词时才建文件夹
    fs::create_dir_all(&dir).map_err(|e| format!("创建歌词文件夹失败：{e}"))?;
    let stem = file_stem(name_fmt, &r.matched_title, &r.matched_artist, qtitle, qartist);
    let path = dir.join(format!("{stem}.lrc"));
    fs::write(&path, text).map_err(|e| format!("写入失败：{e}"))?;
    crate::logbuf::info(&format!("歌词已下载：{}（{}）", path.display(), r.source));
    Ok(path.to_string_lossy().to_string())
}

/// 文件名里不能出现的字符换空格，顺手压掉连续空白和首尾的点/空格。
fn safe_part(s: &str) -> String {
    const BAD: [char; 9] = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
    let cleaned: String = s
        .chars()
        .map(|c| if BAD.contains(&c) || c.is_control() { ' ' } else { c })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c| c == '.' || c == ' ')
        .to_string()
}

/// 拼文件名主干。`name_fmt` 只有两种：`artist-title` / `title-artist`。
fn file_stem(fmt: &str, mtitle: &str, martist: &str, qtitle: &str, qartist: &str) -> String {
    let title = safe_part(if mtitle.trim().is_empty() { qtitle } else { mtitle });
    let artist = safe_part(if martist.trim().is_empty() { qartist } else { martist });
    let joined = if artist.is_empty() {
        title.clone()
    } else if title.is_empty() {
        artist.clone()
    } else if fmt == "title-artist" {
        format!("{title} - {artist}")
    } else {
        format!("{artist} - {title}")
    };
    // 超长名字在 Windows 上容易碰到路径上限，按字符截断（别切坏汉字）
    joined.chars().take(90).collect::<String>().trim_end().to_string()
}

/// YRC（逐字）转标准 LRC：只保留行时间轴。
fn yrc_to_lrc(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let l = line.trim();
        let Some(rest) = l.strip_prefix('[') else {
            continue;
        };
        let Some(end) = rest.find(']') else {
            continue;
        };
        let mut parts = rest[..end].split(',');
        let Some(start) = parts.next().and_then(|x| x.trim().parse::<u64>().ok()) else {
            continue;
        };
        if parts.next().is_none() {
            continue;
        }
        // 去掉每个词前面的 (开始,时长,0)
        let mut text = String::new();
        let mut tail = &rest[end + 1..];
        while let Some(i) = tail.find('(') {
            if let Some(j) = tail[i..].find(')') {
                text.push_str(&tail[..i]);
                tail = &tail[i + j + 1..];
            } else {
                break;
            }
        }
        text.push_str(tail);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let m = start / 60_000;
        let sec = start % 60_000;
        out.push_str(&format!(
            "[{:02}:{:02}.{:02}]{}\n",
            m,
            sec / 1000,
            (sec % 1000) / 10,
            text
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 单源便捷入口，只给下面几个 live 测试用
    fn best_of(mut cands: Vec<(LyricCandidate, Handle)>) -> Option<LyricResult> {
        cands.sort_by(|a, b| {
            b.0.score
                .partial_cmp(&a.0.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for (_, h) in cands {
            if let Some(r) = take_lyric(&h) {
                return Some(r);
            }
        }
        None
    }

    /// cloudsearch 的字段名和老接口不一样：时长叫 `dt`（毫秒）、歌手在 `ar` 里。
    /// 解析错了的表现是"搜到了但候选全空"，且悄无声息 —— 值得钉住。
    #[test]
    fn parses_both_search_payloads() {
        let body = r#"{"code":200,"result":{"songs":[
            {"id":1,"name":"晴天","ar":[{"name":"周杰伦"}],"dt":269000},
            {"id":2,"name":"晴天 (伴奏)","artists":[{"name":"周杰伦"}],"duration":268.5}
        ]}}"#;
        let parsed: NeSearch = serde_json::from_str(body).unwrap();
        let songs = parsed.result.unwrap().songs.unwrap();
        assert_eq!(songs.len(), 2);
        // 新接口：artists 空、走 ar；时长只有 dt
        assert!(songs[0].artists.is_empty());
        assert_eq!(songs[0].ar[0].name, "周杰伦");
        assert!((songs[0].dt / 1000.0 - 269.0).abs() < 0.01);
        // 老接口：duration 是秒
        assert!((songs[1].duration - 268.5).abs() < 0.01);
    }

    #[test]
    #[ignore = "需要联网访问网易云"]
    fn netease_live() {
        let h = best_of(netease_candidates("晴天", "周杰伦", 269.0)).expect("网易云没有返回歌词");
        println!(
            "source={} title={} artist={}",
            h.source, h.matched_title, h.matched_artist
        );
        println!("lrc lines={}", h.lrc.lines().count());
        println!("first 3: {:?}", h.lrc.lines().take(3).collect::<Vec<_>>());
        assert!(h.lrc.lines().count() > 8, "歌词行数太少");
        assert!(!h.lrc.contains("暂无歌词"), "命中了占位歌词");
        assert!(!h.lrc.contains("作词 :"), "制作人名单没被过滤");
    }

    #[test]
    #[ignore = "需要联网访问 lrclib"]
    fn lrclib_live() {
        let h = best_of(lrclib_candidates(
            "Bohemian Rhapsody",
            "Queen",
            355.0,
        ))
        .expect("lrclib 没有返回");
        assert!(h.lrc.lines().count() > 8);
        println!("lrclib lines={}", h.lrc.lines().count());
    }

    /// 60 秒的试听片段不该把正版歌词筛掉
    #[test]
    #[ignore = "需要联网访问 lrclib"]
    fn lrclib_survives_short_duration() {
        let cands = lrclib_candidates("搁浅", "周杰伦", 60.0);
        assert!(!cands.is_empty(), "带 60s 时长把候选全滤掉了");
        let best = cands
            .iter()
            .map(|(c, _)| c.score)
            .fold(f64::NEG_INFINITY, f64::max);
        println!("60s 下的最佳分={best}，候选数={}", cands.len());
        assert!(best >= MIN_SCORE, "60s 下最高分不到阈值");
    }

    #[test]
    fn sanitize_filters_placeholders() {
        assert!(sanitize("[00:00.00]暂无歌词").is_none());
        assert!(sanitize("[00:01.00]作词 : 某人\n[00:02.00]作曲 : 某人").is_none());
        let ok = sanitize("[00:01.00]作词 : 某人\n[00:12.00]第一句\n[00:15.00]第二句").unwrap();
        assert_eq!(ok.lines().count(), 2);
    }

    /// 逐字歌词（YRC）的行头是 `[开始ms,时长ms]`，不能被当成"非时间行"扔掉 ——
    /// 这是逐字高亮大部分时候不生效的根因。
    #[test]
    fn sanitize_keeps_yrc_lines() {
        let raw = "[1000,2000](1000,500,0)逐(1500,500,0)字\n[3000,1500](3000,750,0)第二句";
        let ok = sanitize(raw).expect("yrc 整篇被扔了");
        assert_eq!(ok.lines().count(), 2);
        assert!(ok.contains("(1000,500,0)"));
    }

    /// 逐字稿开头的"作词/作曲"是 `[0,0](0,0,0) 作词 : 某某`，
    /// 剥掉词标记后必须认得出来并丢掉，否则词板第一句就是署名。
    #[test]
    fn sanitize_drops_yrc_credits() {
        let raw = "[0,0](0,0,0) 作词 : 唐恬\n[0,0](0,0,0) 作曲 : 钱雷\n\
                   [1000,2000](1000,500,0)都(1500,500,0)是勇敢的\n\
                   [3000,1500](3000,750,0)愛(3750,750,0)你";
        let ok = sanitize(raw).expect("整篇被判成无效");
        assert_eq!(ok.lines().count(), 2);
        assert!(ok.contains("是勇敢的"));
        assert!(!ok.contains("作词"));
        assert_eq!(strip_yrc_words("(1000,500,0)都(1500,500,0)是"), "都是");
    }

    /// 落盘：路径 = exe 同级 `歌词/歌手 - 歌名.lrc`，内容是标准 LRC
    #[test]
    fn save_lyric_file_writes_lrc() {
        let r = LyricResult {
            lrc: "[00:01.00]第一句\n[00:03.00]第二句".into(),
            trans: String::new(),
            yrc: String::new(),
            source: "网易云".into(),
            source_id: "netease".into(),
            matched_title: "歌名".into(),
            matched_artist: "歌手".into(),
        };
        let path = save_lyric_file(&r, "artist-title", "x", "y").expect("写盘失败");
        assert!(path.ends_with("歌手 - 歌名.lrc"), "{path}");
        let body = fs::read_to_string(&path).expect("读回失败");
        assert!(body.contains("第一句"));
        let _ = fs::remove_file(&path);
    }

    fn fake(id: &str, score: f64) -> LyricCandidate {
        LyricCandidate {
            source: id.into(),
            source_id: id.into(),
            title: "t".into(),
            artist: "a".into(),
            duration: 0.0,
            synced: true,
            score,
            chosen: false,
        }
    }

    /// 换歌时"缓存只带回一条"的垫底清单要能立刻顶掉上一首的清单。
    ///
    /// 以前这条用 at=0 当"最低优先级"，结果被上一首正常的毫秒级 at 挡掉：
    /// LAST 里一直挂着上一首的 track，前端比对不上就一直显示
    /// 「正在换成这首歌的搜索结果…」——而歌词其实早就装好了。
    #[test]
    fn cache_fallback_board_replaces_previous_track() {
        // 用极大的时刻：其它测试（联网那几条）也会往这同一份全局清单里写，
        // 用真实毫秒数会被它们穿插进来越搞越乱，抬到 MAX 附近就只有这份能生效。
        const T0: u64 = u64::MAX - 100;
        if let Ok(mut g) = LAST.lock() {
            *g = None;
        }
        publish_candidates("上一首", "某人", "sig", &[fake("src", 1.0)], Some(0), T0);

        publish_candidates("予明日的叶笺", "HOYO-MiX", "sig", &[fake("src", 1.0)], Some(0), T0 + 50);
        let got = last_candidates().expect("换歌后的单条清单应当生效");
        assert_eq!(got.track, track_key("予明日的叶笺", "HOYO-MiX"));
        assert_eq!(got.items.len(), 1);
        assert!(got.items[0].chosen);

        // 上一首那条更早发起、晚回来的搜索结果，不许把新歌顶掉
        publish_candidates("上一首", "某人", "sig", &[fake("src", 1.0)], Some(0), T0 + 20);
        let got = last_candidates().unwrap();
        assert_eq!(
            got.track,
            track_key("予明日的叶笺", "HOYO-MiX"),
            "过早发起的结果不该覆盖换歌后的清单"
        );
    }

    /// 用户把本地文件夹拖到第一位，就该用本地那份 —— 哪怕网易云因为有时长加分更高
    #[test]
    fn priority_beats_higher_score() {
        let specs = vec![
            SourceSpec {
                id: "local:1".into(),
                kind: "local".into(),
                path: "D:/lrc".into(),
                ..Default::default()
            },
            SourceSpec {
                id: "netease".into(),
                kind: "builtin".into(),
                path: String::new(),
                ..Default::default()
            },
        ];
        let cands = vec![fake("netease", 110.0), fake("local:1", 86.0)];
        assert_eq!(claim_index(&cands, &specs), Some(1));
    }

    /// 但第一位只有蹭名条目（被压到 45 分）时不认，顺延到下一位
    #[test]
    fn weak_top_source_falls_through() {
        let specs = vec![
            SourceSpec {
                id: "local:1".into(),
                kind: "local".into(),
                path: "D:/lrc".into(),
                ..Default::default()
            },
            SourceSpec {
                id: "netease".into(),
                kind: "builtin".into(),
                path: String::new(),
                ..Default::default()
            },
        ];
        let cands = vec![fake("local:1", 45.0), fake("netease", 110.0)];
        assert_eq!(claim_index(&cands, &specs), Some(1));
    }

    /// 查询里只是"包含"了一个短歌名（《雪人》之于"奥黛塔，快去陪我堆个雪人吧"）
    /// 不算匹配，不该出现在结果里
    #[test]
    fn short_snippet_in_query_is_weak() {
        let s = unified_score("奥黛塔，快去陪我堆个雪人吧", "", 0.0, "雪人", "沈音音", 0.0, true);
        assert!(s < MIN_SCORE, "弱匹配分数过高：{s}");
        // 反过来（查询没打全）仍然算有效匹配
        let p = unified_score("奥黛塔", "", 0.0, "奥黛塔，快去陪我堆个雪人吧", "洛天依", 0.0, true);
        assert!(p >= MIN_SCORE, "没打全的歌名被误杀：{p}");
    }

    #[test]
    fn yrc_to_lrc_keeps_line_times_only() {
        let raw = "[61000,1200](61000,600,0)逐(61600,600,0)字";
        assert_eq!(yrc_to_lrc(raw), "[01:01.00]逐字\n");
    }

    #[test]
    fn file_stem_orders_and_sanitizing() {
        assert_eq!(file_stem("artist-title", "歌名", "歌手", "x", "y"), "歌手 - 歌名");
        assert_eq!(file_stem("title-artist", "歌名", "歌手", "x", "y"), "歌名 - 歌手");
        assert_eq!(file_stem("artist-title", "", "", "歌名", "歌手"), "歌手 - 歌名");
        assert_eq!(safe_part("a/b:c*?"), "a b c");
        assert_eq!(safe_part("  尾巴有空格.  "), "尾巴有空格");
    }

    /// lrc.cx 的 LRC 带 [Verse] / [Chorus]，这些行不能算歌词
    #[test]
    fn sanitize_drops_section_tags() {
        let raw = "[Verse]\n[00:16.16]久未放晴的天空\n[Chorus]\n[00:20.09]依舊留著妳的笑容";
        let ok = sanitize(raw).expect("整段被判成无效");
        assert_eq!(ok.lines().count(), 2);
        assert!(!ok.contains("[Verse]"));
        assert!(!ok.contains("[Chorus]"));
    }

    #[test]
    fn time_tag_detection() {
        assert!(is_time_tag("[00:16.162]"));
        assert!(is_time_tag("[1:02.30]"));
        assert!(is_time_tag("[00:12]"));
        assert!(!is_time_tag("[Verse]"));
        assert!(!is_time_tag("[ti:歌名]"));
        assert!(!is_time_tag("普通一行"));
    }

    /// 蹭名条目（歌名一样、歌手不对）必须输给歌手对得上的正规条目
    #[test]
    fn cover_entries_lose_to_original() {
        // 营销号：名字对，歌手不对，时长 72s（双方都不到 90，时长不参与）
        let junk = unified_score(
            "搁浅",
            "周杰伦",
            60.0,
            "搁浅(我只能永远读着对白)",
            "沈幼楚",
            72.0,
            true,
        );
        // 原版：名字、歌手、时长全对上
        let original = unified_score("搁浅", "周杰伦", 240.0, "搁浅", "周杰伦", 240.0, true);
        // 翻唱：名字对、时长接近，但歌手不对 —— 只能拿压过分，仍然可用
        let cover = unified_score("搁浅", "周杰伦", 240.0, "搁浅", "文太Vent.T", 244.0, true);
        println!("junk={junk} cover={cover} original={original}");
        assert!(junk <= 45.0, "蹭名条目分数过高：{junk}");
        assert!(cover <= 45.0, "歌手不对的条目没被压分：{cover}");
        assert!(original > junk, "原版没能赢过蹭名条目");
        assert!(original >= MIN_SCORE, "原版分数不到阈值");
    }

    /// 歌手对上了就不该再被压分
    #[test]
    fn matching_artist_not_capped() {
        let s = unified_score("搁浅", "周杰伦", 240.0, "搁浅", "周杰伦", 240.0, true);
        assert!(s > 100.0, "正常匹配分数异常：{s}");
    }

    #[test]
    fn cache_key_differs_by_prefer_and_version() {
        let a = cache_key("晴天", "周杰伦", "", "");
        let b = cache_key("晴天", "周杰伦", "lrclib", "");
        let c = cache_key("晴天", "周杰伦", "", "netease|晴天|周杰伦");
        assert_ne!(a, b, "不同词源共用了同一个缓存键");
        assert_ne!(a, c, "手动选中的候选没进缓存键");
        assert_eq!(a.len(), 16);
    }

    /// 用户报的现场：QQ 音乐报 60 秒试听片段，结果选中了「沈幼楚」那版营销号歌词。
    /// 修完之后同一个输入不能再落到那条上。
    #[test]
    fn short_duration_avoids_keyword_bait() {
        let specs: Vec<SourceSpec> = [SRC_NETEASE, SRC_LRCLIB]
            .iter()
            .map(|id| SourceSpec {
                id: (*id).into(),
                kind: "builtin".into(),
                path: String::new(),
                ..Default::default()
            })
            .collect();
        let (cands, _handles) = collect("搁浅", "周杰伦", 60.0, &specs);
        assert!(!cands.is_empty(), "一条候选都没有");

        let mut order: Vec<usize> = (0..cands.len()).collect();
        order.sort_by(|a, b| {
            cands[*b]
                .score
                .partial_cmp(&cands[*a].score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for &i in order.iter().take(5) {
            println!(
                "{:>4} 分 | {} | {} / {} / {}s",
                cands[i].score as i64,
                cands[i].source,
                cands[i].title,
                cands[i].artist,
                cands[i].duration.round() as i64
            );
        }
        let chosen = order
            .iter()
            .find(|i| cands[**i].score >= MIN_SCORE)
            .copied()
            .expect("没有任何候选过阈值");
        assert_ne!(
            cands[chosen].artist, "沈幼楚",
            "又选中了蹭名条目：{}",
            cands[chosen].title
        );
    }

    /// 手动匹配：标题本身搜不出来（视频标题/播客名），给了关键词就该按关键词搜
    #[test]
    fn manual_query_overrides_bad_title() {
        let specs = vec![SourceSpec {
            id: SRC_LRCLIB.into(),
            kind: "builtin".into(),
            path: String::new(),
            ..Default::default()
        }];
        let q = SearchQuery {
            title: "晴天".into(),
            artist: "周杰伦".into(),
        };
        let hit = fetch_sync("【4K修复】某个根本搜不到的视频标题 P1", "", 0.0, &specs, "", Some(&q))
            .expect("按手动关键词应该能搜到");
        assert!(
            hit.matched_title.contains("晴"),
            "搜到的不是晴天：{} / {}",
            hit.matched_title,
            hit.matched_artist
        );
    }

    /// 上限裁剪：留下最新的 N 份，旧的全删；0 = 不限，一份不动
    #[test]
    fn prune_keeps_newest_and_respects_zero() {
        let dir = std::env::temp_dir().join(format!("lf-cache-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("建临时目录");
        for i in 0..5u64 {
            let p = dir.join(format!("{i}.json"));
            fs::write(&p, "{}").expect("写缓存");
            let f = fs::OpenOptions::new().write(true).open(&p).expect("打开");
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000 + i);
            f.set_modified(t).expect("改时间");
        }
        // 0 = 不限制
        assert_eq!(prune_dir(&dir, 0), 0);
        assert_eq!(cache_entries_in(&dir).len(), 5);
        // 收到 2 份：最旧的 0/1/2 被删，留下 3/4
        assert_eq!(prune_dir(&dir, 2), 3);
        let left = cache_entries_in(&dir);
        assert_eq!(left.len(), 2);
        assert!(!dir.join("0.json").exists());
        assert!(!dir.join("2.json").exists());
        assert!(dir.join("3.json").exists());
        assert!(dir.join("4.json").exists());
        // 再收一次没有可删的
        assert_eq!(prune_dir(&dir, 2), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 标题清洗开关：关掉后关键词原样用播放器报的标题/歌手，
    /// 只把"未知歌手"这类占位值归一化成空
    #[test]
    fn title_clean_toggle_keeps_raw_terms() {
        let raw = "【官方MV】《青鸟衔风》 - 哔哩哔哩";
        // 默认开着：清洗成书名号里的歌名
        assert_eq!(auto_terms(raw, "歌手未知"), ("青鸟衔风".into(), "".into()));
        TITLE_CLEAN.store(false, Ordering::Relaxed);
        assert_eq!(
            auto_terms(raw, "歌手未知"),
            (raw.trim().to_string(), "".into())
        );
        assert_eq!(
            auto_terms(" 晴天 ", " 周杰伦 "),
            ("晴天".into(), "周杰伦".into())
        );
        TITLE_CLEAN.store(true, Ordering::Relaxed);
        assert_eq!(auto_terms(raw, "歌手未知"), ("青鸟衔风".into(), "".into()));
    }
}
