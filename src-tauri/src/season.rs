//! 新年彩蛋：每年 12-31 21:00:00 ～ 次年 1-3 23:59:59（本机时间）启用。
//!
//! - 主文案由前端按年份本地生成，这里只负责判定是否在窗口内、给出年份；
//! - 副标题从仓库单行文本文件拉取，成功则更新本地缓存；失败时用半年内的缓存，
//!   无缓存或缓存超过半年则返回空串（前端只显示主文案）；
//! - 有网络时用响应头 `Date` 在线校准本机时间：偏差在 1 天内视为可信、按本机时间切换；
//!   偏差超过 1 天视为本机时间异常，不启用彩蛋（防止改系统时间在其他时间触发）；
//! - 调试入口只在 debug 构建编译进来，release 正式包不存在。

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// 副标题文件（仓库 main 分支，一行文本）
const SUBTITLE_URL: &str =
    "https://raw.githubusercontent.com/YuuLuoLuo/LyricsFloat/main/season/newyear-subtitle.txt";
/// 直连失败时的镜像回退
const SUBTITLE_MIRROR: &str =
    "https://ghproxy.net/https://raw.githubusercontent.com/YuuLuoLuo/LyricsFloat/main/season/newyear-subtitle.txt";

/// 在线校时允许的误差：1 天
const CLOCK_TOLERANCE_SECS: i64 = 86_400;
/// 副标题缓存有效期：半年按 183 天计
const CACHE_MAX_AGE_SECS: i64 = 183 * 86_400;
/// 副标题最大长度（字符）
const SUBTITLE_MAX_CHARS: usize = 60;

#[derive(Clone, Debug, Serialize, Default, PartialEq)]
pub struct SeasonInfo {
    pub active: bool,
    /// 祝福的年份（12-31 为下一年，1 月为当年）
    pub year: i32,
    /// 副标题；没有可信副标题时为空串（前端隐藏）
    pub subtitle: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Parts {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
}

/// 判断某个本地时刻是否在跨年窗口内，返回应祝福的年份。
fn season_year(p: &Parts) -> Option<i32> {
    if p.month == 12 && p.day == 31 && p.hour >= 21 {
        return Some(p.year + 1);
    }
    if p.month == 1 && p.day <= 3 {
        return Some(p.year);
    }
    None
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(windows)]
fn local_parts() -> Option<Parts> {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st = unsafe { GetLocalTime() };
    if st.wYear == 0 {
        return None;
    }
    Some(Parts {
        year: st.wYear as i32,
        month: st.wMonth as u32,
        day: st.wDay as u32,
        hour: st.wHour as u32,
        minute: st.wMinute as u32,
        second: st.wSecond as u32,
    })
}

#[cfg(not(windows))]
fn local_parts() -> Option<Parts> {
    None
}

/// 清理副标题：只取第一行、去控制字符、压缩空白、限制长度。
fn sanitize_subtitle(raw: &str) -> String {
    let line = raw
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let cleaned: String = line
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    cleaned.chars().take(SUBTITLE_MAX_CHARS).collect()
}

/// RFC 1123 日期 → Unix 秒（HTTP `Date` 头，GMT）。
fn parse_http_date(s: &str) -> Option<i64> {
    // 例：Wed, 30 Dec 2026 15:00:00 GMT
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let year: i32 = parts[3].parse().ok()?;
    let clock: Vec<&str> = parts[4].split(':').collect();
    if clock.len() != 3 {
        return None;
    }
    let hh: i64 = clock[0].parse().ok()?;
    let mm: i64 = clock[1].parse().ok()?;
    let ss: i64 = clock[2].parse().ok()?;
    let month = match parts[2].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let day: i64 = parts[1].trim_end_matches(',').parse().ok()?;
    if !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    Some(days_from_civil(year as i64, month as i64, day) * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// 公历日期 → 自 1970-01-01 起的天数（Howard Hinnant 算法）。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SubtitleCache {
    text: String,
    /// 成功拉取时的 Unix 秒
    fetched_at: i64,
}

fn cache_path() -> Option<PathBuf> {
    crate::settings_io::data_dir().map(|d| d.join("season-cache.json"))
}

fn read_cache() -> Option<SubtitleCache> {
    let p = cache_path()?;
    let text = fs::read_to_string(p).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_cache(text: &str, fetched_at: i64) {
    let Some(p) = cache_path() else { return };
    let c = SubtitleCache {
        text: text.to_string(),
        fetched_at,
    };
    if let Ok(s) = serde_json::to_string(&c) {
        let _ = fs::write(p, s);
    }
}

/// 缓存副标题：超过半年或没有缓存返回空串
fn cached_subtitle(now: i64) -> String {
    match read_cache() {
        Some(c) if !c.text.trim().is_empty() && now.saturating_sub(c.fetched_at) <= CACHE_MAX_AGE_SECS => {
            c.text
        }
        _ => String::new(),
    }
}

/// 拉一次 URL，返回（正文，服务器 Date 的 Unix 秒）。代理候选依次尝试，最后直连。
fn http_get_with_date(url: &str) -> Option<(String, Option<i64>)> {
    let mut proxies = crate::net::proxy_candidates();
    proxies.push(String::new()); // 空串 = 直连兜底
    for px in proxies {
        let proxy = if px.is_empty() { None } else { Some(px.as_str()) };
        let agent = crate::net::agent(Duration::from_secs(2), Duration::from_secs(3), proxy);
        let req = agent
            .get(url)
            .set("User-Agent", "LyricsFloat-Season/1")
            .set("Accept", "text/plain, */*");
        match req.call() {
            Ok(resp) => {
                let date = resp.header("date").and_then(parse_http_date);
                match resp.into_string() {
                    Ok(body) => return Some((body, date)),
                    Err(_) => continue,
                }
            }
            Err(_) => continue,
        }
    }
    None
}

#[derive(Clone, Debug)]
struct Checked {
    /// 本次校验时的本机 Unix 秒
    wall_at: i64,
    year: i32,
    /// 在线校时发现本机时间偏差超过容差：本轮不启用
    rejected: bool,
    subtitle: String,
}

static STATE: Mutex<Option<Checked>> = Mutex::new(None);

fn verify_and_subtitle(now: i64, year: i32) -> Checked {
    let mut body: Option<String> = None;
    let mut server_date: Option<i64> = None;
    for url in [SUBTITLE_URL, SUBTITLE_MIRROR] {
        if let Some((b, d)) = http_get_with_date(url) {
            body = Some(b);
            server_date = d;
            break;
        }
    }
    let rejected = match server_date {
        Some(d) => (now - d).abs() > CLOCK_TOLERANCE_SECS,
        None => false, // 无网络：退回本机时间判定
    };
    let subtitle = match body.as_deref().map(sanitize_subtitle) {
        Some(s) if !s.is_empty() => {
            write_cache(&s, server_date.unwrap_or(now));
            s
        }
        _ => cached_subtitle(now),
    };
    if rejected {
        crate::logbuf::warn(&format!(
            "跨年主题：本机时间与在线时间相差超过 1 天，不启用（在线时间戳 {}，本机 {}）",
            server_date.unwrap_or(0),
            now
        ));
    } else if server_date.is_some() {
        crate::logbuf::info(&format!("跨年主题：在线校时通过（本机时间可信）"));
    } else {
        crate::logbuf::info("跨年主题：无网络，按本机时间判定");
    }
    Checked {
        wall_at: now,
        year,
        rejected,
        subtitle,
    }
}

/// 调试入口：仅 debug 构建存在。
#[cfg(debug_assertions)]
fn debug_season_override() -> Option<Option<Parts>> {
    let raw = std::env::var("LYRICSFLOAT_SEASON_DEBUG").ok()?;
    let v = raw.trim();
    if v.is_empty() {
        return None;
    }
    if v.eq_ignore_ascii_case("off") {
        return Some(None);
    }
    parse_debug_datetime(v).map(Some)
}

/// 解析 `YYYY-MM-DDTHH:MM[:SS]`（秒可省，也允许只用空格分隔）
#[cfg(debug_assertions)]
fn parse_debug_datetime(v: &str) -> Option<Parts> {
    let v = v.trim().replace(' ', "T");
    let (date, time) = v
        .split_once('T')
        .map(|(a, b)| (a, Some(b)))
        .unwrap_or((v.as_str(), None));
    let d: Vec<&str> = date.split('-').collect();
    if d.len() != 3 {
        return None;
    }
    let year: i32 = d[0].parse().ok()?;
    let month: u32 = d[1].parse().ok()?;
    let day: u32 = d[2].parse().ok()?;
    let (hour, minute, second) = match time {
        Some(t) => {
            let t = t.trim_end_matches('Z');
            let tm: Vec<&str> = t.split(':').collect();
            if tm.len() < 2 {
                return None;
            }
            (
                tm[0].parse().ok()?,
                tm[1].parse().ok()?,
                tm.get(2).and_then(|s| s.parse().ok()).unwrap_or(0),
            )
        }
        None => (12, 0, 0),
    };
    Some(Parts {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

fn compute_status() -> SeasonInfo {
    let now = unix_now();

    #[cfg(debug_assertions)]
    if let Some(ov) = debug_season_override() {
        return match ov {
            None => SeasonInfo::default(),
            Some(p) => match season_year(&p) {
                Some(y) => {
                    // 调试预览也走缓存/拉取逻辑（不校时）
                    let subtitle = match http_get_with_date(SUBTITLE_URL)
                        .or_else(|| http_get_with_date(SUBTITLE_MIRROR))
                        .map(|(b, _)| sanitize_subtitle(&b))
                    {
                        Some(s) if !s.is_empty() => {
                            write_cache(&s, now);
                            s
                        }
                        _ => cached_subtitle(now),
                    };
                    SeasonInfo {
                        active: true,
                        year: y,
                        subtitle,
                    }
                }
                None => SeasonInfo::default(),
            },
        };
    }

    let Some(parts) = local_parts() else {
        return SeasonInfo::default();
    };
    let Some(year) = season_year(&parts) else {
        if let Ok(mut g) = STATE.lock() {
            *g = None;
        }
        return SeasonInfo::default();
    };

    let mut guard = match STATE.lock() {
        Ok(g) => g,
        Err(_) => return SeasonInfo::default(),
    };
    let need_check = match guard.as_ref() {
        None => true,
        Some(c) => c.year != year || (now - c.wall_at).abs() > CLOCK_TOLERANCE_SECS,
    };
    if need_check {
        *guard = Some(verify_and_subtitle(now, year));
    }
    let c = match guard.as_ref() {
        Some(c) => c.clone(),
        None => return SeasonInfo::default(),
    };
    if c.rejected {
        SeasonInfo {
            active: false,
            year,
            subtitle: String::new(),
        }
    } else {
        SeasonInfo {
            active: true,
            year,
            subtitle: c.subtitle,
        }
    }
}

/// 设置页轮询用：返回当前是否应启用新年主题、祝福年份与副标题。
#[tauri::command]
pub async fn season_status() -> SeasonInfo {
    tauri::async_runtime::spawn_blocking(compute_status)
        .await
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> Parts {
        Parts {
            year: y,
            month: m,
            day: d,
            hour: hh,
            minute: mm,
            second: ss,
        }
    }

    #[test]
    fn season_window_boundaries() {
        assert_eq!(season_year(&at(2026, 12, 31, 20, 59, 59)), None);
        assert_eq!(season_year(&at(2026, 12, 31, 21, 0, 0)), Some(2027));
        assert_eq!(season_year(&at(2027, 1, 1, 0, 0, 0)), Some(2027));
        assert_eq!(season_year(&at(2027, 1, 3, 23, 59, 59)), Some(2027));
        assert_eq!(season_year(&at(2027, 1, 4, 0, 0, 0)), None);
        assert_eq!(season_year(&at(2026, 12, 30, 23, 0, 0)), None);
    }

    #[test]
    fn http_date_parse() {
        let t = parse_http_date("Wed, 30 Dec 2026 15:00:00 GMT").unwrap();
        assert_eq!(t, 1_798_642_800);
        assert!(parse_http_date("garbage").is_none());
    }

    #[test]
    fn subtitle_sanitize() {
        assert_eq!(sanitize_subtitle("  愿新岁胜旧年，所求皆如愿 \r\n第二行 "), "愿新岁胜旧年，所求皆如愿");
        assert_eq!(sanitize_subtitle("  \n\n "), "");
        let long = "字".repeat(80);
        assert_eq!(sanitize_subtitle(&long).chars().count(), SUBTITLE_MAX_CHARS);
    }

    #[test]
    fn cache_freshness_half_year() {
        let day = 86_400;
        let now = 2_000_000_000i64;
        let tmp = std::env::temp_dir().join(format!("lf-season-test-{}.json", std::process::id()));
        // 直接测判断逻辑
        let fresh = SubtitleCache {
            text: "文案".into(),
            fetched_at: now - 183 * day,
        };
        assert!(now.saturating_sub(fresh.fetched_at) <= CACHE_MAX_AGE_SECS);
        let stale = SubtitleCache {
            text: "文案".into(),
            fetched_at: now - 183 * day - 1,
        };
        assert!(now.saturating_sub(stale.fetched_at) > CACHE_MAX_AGE_SECS);
        let _ = tmp;
    }
}
