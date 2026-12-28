//! 软件内更新：下载新版 → 校验 → 重启替换。
//!
//! 替换由**新下载的那个 exe 自己**完成：主进程启动它并带上
//! `--apply-update <旧exe路径> <旧pid>`，它在抢单实例互斥之前接管：
//! 等旧进程退出 → 备份旧 exe → 复制自己覆盖旧 exe → 启动 → 退出。
//!
//! 为什么不用 .bat：中文路径 + 代码页 + 控制台闪窗 + 杀软对"批处理替换 exe"更敏感。
//! 新 exe 本来就是同目录下的另一个文件，它可以覆盖旧文件；旧进程退出后不会有占用。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::about::{ver_cmp, APP_VERSION, REPO};

/// Release 里那个固定名字的附件（README 的直链也在用它）
const ASSET: &str = "LyricsFloat.exe";
/// 单连接旧路径（服务器不支持 Range 时）下载慢到这样就直接放弃
const MAX_WAIT: Duration = Duration::from_secs(180);
/// 分段下载时多久没有任何新字节算网络错误
const STALL_WAIT: Duration = Duration::from_secs(24);
/// 单个分片最多尝试次数（会轮换代理/直连线路）
const SEG_ATTEMPTS: u32 = 4;
/// 分段最小长度：文件很小就不硬拆成很多段
const MIN_SEG_BYTES: u64 = 128 * 1024;
/// 太小的文件肯定不是我们的程序
const MIN_BYTES: u64 = 1024 * 1024;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 已经下载好、等用户点"立即重启"的那份 exe
static READY: Mutex<Option<String>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);

/// 下载下来的安装包固定用这个名字，右上角的文件名不用跟着版本变
const STAGED: &str = "LyricsFloat.exe";
/// 换完之后程序统一叫这个名字（用户可能从测试名/旧名升上来）
const EXE_NAME: &str = "LyricsFloat.exe";
/// 安装包的版本号：放进文件名会被用户改坏，单独存一份
const STAGED_META: &str = "LyricsFloat.json";
/// 断点续传清单（记录版本、文件校验器与分段布局）
const MANIFEST: &str = "LyricsFloat.dl.json";
/// 合并后的半成品（分段下载完成后先合并到这里，校验通过才改名）
const PART: &str = "LyricsFloat.exe.part";

#[derive(Clone, Serialize, serde::Deserialize)]
pub struct StagedMeta {
    pub version: String,
}

/// 下好待装的版本信息（路径 + 版本号）
#[derive(Clone, Serialize)]
pub struct ReadyInfo {
    pub path: String,
    pub version: String,
}

#[derive(Clone, Serialize)]
pub struct Progress {
    pub received: u64,
    pub total: u64,
    pub percent: u32,
}

/// 下载目录：数据目录下的 `update/`，和 exe 所在目录无关 ——
/// 便携版放在 U 盘、只读目录时也能下载。
fn update_dir() -> Option<PathBuf> {
    let dir = crate::settings_io::data_dir()?.join("update");
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn read_staged_meta(dir: &Path) -> Option<StagedMeta> {
    let text = fs::read_to_string(dir.join(STAGED_META)).ok()?;
    let m: StagedMeta = serde_json::from_str(&text).ok()?;
    (!m.version.trim().is_empty()).then_some(m)
}

/// 下载新版 exe，返回暂存文件路径。
///
/// `expected` 是"界面看到的那个最新版本号"：下载完核对一遍，
/// 对不上说明下到的是旧版（Release 换了、缓存/CDN 落后），直接删掉重来，
/// 免得用户点重启装了个旧包。
#[tauri::command]
pub async fn update_download(
    app: AppHandle,
    expected: Option<String>,
    segments: Option<u32>,
) -> Result<String, String> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("正在下载中".into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    let res = tauri::async_runtime::spawn_blocking(move || {
        download_blocking(&app, expected, segments)
    })
    .await
    .map_err(|e| e.to_string())?;
    BUSY.store(false, Ordering::SeqCst);
    match &res {
        Ok(p) => {
            if let Ok(mut g) = READY.lock() {
                *g = Some(p.clone());
            }
        }
        Err(e) => crate::logbuf::warn(&format!("更新下载失败：{e}")),
    }
    res
}

/// 取消下载：传输中的分片会在下一个数据块处退出，并删除已下载的分段与清单。
/// （主动取消才删除；网络错误/关掉软件都保留进度，下次可续传。）
#[tauri::command]
pub fn update_cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// 已经下好的新版（设置页重开时用来恢复"立即重启"按钮）。
#[tauri::command]
pub fn update_ready() -> Option<ReadyInfo> {
    let ready = READY.lock().ok().and_then(|g| g.clone())?;
    let path = Path::new(&ready);
    // 上次下好但没装、文件又被删了：别把按钮留在那里骗人
    if !path.is_file() {
        if let Ok(mut g) = READY.lock() {
            *g = None;
        }
        return None;
    }
    // 版本从旁挂的 json 里读；读不到就当这份文件不可信
    let version = path
        .parent()
        .and_then(read_staged_meta)
        .map(|m| m.version)
        .unwrap_or_default();
    if version.is_empty() {
        return None;
    }
    Some(ReadyInfo {
        path: ready,
        version,
    })
}

/// 丢掉已经下载的那份（版本对不上、文件坏了时用）
#[tauri::command]
pub fn update_discard() {
    if let Ok(mut g) = READY.lock() {
        *g = None;
    }
    if let Some(dir) = update_dir() {
        let _ = fs::remove_file(dir.join(STAGED));
        let _ = fs::remove_file(dir.join(STAGED_META));
        purge_partials(&dir);
    }
}

/// 装配更新：**由当前进程自己换文件**，不再委托给下载下来的那个 exe。
///
/// 委托的写法有两个坑，都实测踩过：
/// 1. 旧进程 `exit` 和子进程开始干活之间有竞争，子进程可能还没等到就退出；
/// 2. 换文件失败只发生在子进程里，主进程已经关了，用户看到的就是"点了重启什么都没发生"。
///
/// 现在自己动手：先把自己改名让位（运行中的 exe 不能覆盖，但可以改名），
/// 把新 exe 写到原路径，校验大小，再启动它。任何一步失败都改回来并报错，
/// 旧版本保证还能跑。
#[tauri::command]
pub fn update_apply(app: AppHandle) -> Result<(), String> {
    let staged = READY
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .ok_or_else(|| "还没有下载好更新".to_string())?;
    let staged_path = Path::new(&staged);
    if !staged_path.is_file() {
        // 用户手动把安装包删了：连同 READY 一起清掉，界面才能退回"下载更新"
        if let Ok(mut g) = READY.lock() {
            *g = None;
        }
        return Err("更新文件不见了，请重新下载".into());
    }
    let old = std::env::current_exe().map_err(|e| format!("定位自身失败：{e}"))?;
    let dir = old
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "定位自身目录失败".to_string())?;
    // 换完以后统一叫 LyricsFloat.exe：用户拿到的应该是这个常规名字，
    // 而不是当初随手改过的测试文件名。
    let target = dir.join(EXE_NAME);
    let bak = old.with_extension("exe.old");
    let _ = fs::remove_file(&bak);
    // 目标位置若是一个先前的副本（名字已经对了但不是当前在跑的那个），直接让位
    if target != old && target.exists() {
        let _ = fs::rename(&target, dir.join("LyricsFloat.exe.old"));
    }

    // 1) 让位：改不了名就别往下走，旧文件原样还在
    if let Err(e) = fs::rename(&old, &bak) {
        return Err(format!("无法替换（旧文件正被占用）：{e}"));
    }

    // 2) 写新 exe + 校验大小，失败立刻还原
    let want = fs::metadata(staged_path).map(|m| m.len()).unwrap_or(0);
    let ok = fs::copy(staged_path, &target).is_ok()
        && fs::metadata(&target).map(|m| m.len()).unwrap_or(0) == want
        && want > 0;
    if !ok {
        let _ = fs::remove_file(&target);
        let _ = fs::rename(&bak, &old);
        return Err("写入新版本失败，已还原旧版本".into());
    }

    // 3) 拉起新版本；起不来就把旧的放回去并自己重启。
    // 把本进程的 pid 交给它：它会等我们真的退出后再抢单实例锁。
    let pid = std::process::id().to_string();
    if let Err(e) = Command::new(&target).arg("--updated").arg(&pid).spawn() {
        let _ = fs::remove_file(&target);
        let _ = fs::rename(&bak, &old);
        let _ = Command::new(&old).spawn();
        return Err(format!("启动新版本失败：{e}"));
    }

    crate::logbuf::info(&format!(
        "准备更新：{staged} → {}（旧文件备份为 {}）",
        target.display(),
        bak.display()
    ));
    // 安装包已经用掉了；备份留给下次启动的 cleanup 去删
    let _ = fs::remove_file(staged_path);
    app.exit(0);
    Ok(())
}

// ---------------------------------------------------------------- 下载

/// 断点续传清单：只记录能判断“还是不是同一个文件”的信息，进度本身在分段文件的长度里。
#[derive(Clone, Serialize, Deserialize, Debug)]
struct Manifest {
    version: String,
    size: u64,
    etag: String,
    last_modified: String,
    sha256: String,
    segments: usize,
    seg_size: u64,
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST)
}

fn seg_path(dir: &Path, i: usize) -> PathBuf {
    dir.join(format!("{PART}.{i}"))
}

fn read_manifest(dir: &Path) -> Option<Manifest> {
    let text = fs::read_to_string(manifest_path(dir)).ok()?;
    let m: Manifest = serde_json::from_str(&text).ok()?;
    (m.segments >= 1 && m.segments <= 64 && m.seg_size > 0 && m.size > 0).then_some(m)
}

fn write_manifest(dir: &Path, m: &Manifest) {
    if let Ok(text) = serde_json::to_string(m) {
        let _ = fs::write(manifest_path(dir), text);
    }
}

/// 清掉所有下载中间文件（清单、合并半成品、各分段）
fn purge_partials(dir: &Path) {
    let _ = fs::remove_file(manifest_path(dir));
    let _ = fs::remove_file(dir.join(PART));
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(&format!("{PART}.")) || name.starts_with("curl_meta_") {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

fn normalize_ver(s: &str) -> String {
    s.trim().trim_start_matches(['v', 'V']).to_string()
}

fn content_range_total(v: &str) -> Option<u64> {
    v.rsplit('/').next()?.trim().parse::<u64>().ok()
}

fn build_routes() -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = Vec::new();
    for p in crate::net::proxy_candidates() {
        if !out.iter().any(|x| x.as_deref() == Some(p.as_str())) {
            out.push(Some(p));
        }
    }
    if !out.iter().any(|x| x.is_none()) {
        out.push(None);
    }
    out
}

#[derive(Clone)]
struct RemoteMeta {
    url: String,
    size: u64,
    etag: String,
    last_modified: String,
    sha256: String,
    version: String,
    ranges: bool,
}

fn parse_release_asset_json(text: &str) -> Option<(String, String)> {
    let json: serde_json::Value = serde_json::from_str(text).ok()?;
    let tag = normalize_ver(json.get("tag_name").and_then(|v| v.as_str()).unwrap_or(""));
    let assets = json.get("assets").and_then(|v| v.as_array())?;
    for a in assets {
        if a.get("name").and_then(|v| v.as_str()) == Some(ASSET) {
            let digest = a
                .get("digest")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .strip_prefix("sha256:")
                .unwrap_or("")
                .to_ascii_lowercase();
            return Some((tag, digest));
        }
    }
    None
}

/// 查 GitHub API 里该 Release 的资产摘要（sha256）与版本号；失败返回 None。
fn fetch_release_asset(proxy: Option<&str>) -> Option<(String, String)> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let agent = crate::net::agent(Duration::from_secs(6), Duration::from_secs(10), proxy);
    let resp = agent
        .get(&url)
        .set("User-Agent", "lyricsfloat-updater")
        .set("Accept", "application/vnd.github+json")
        .call()
        .ok()?;
    let text = resp.into_string().ok()?;
    parse_release_asset_json(&text)
}

fn parse_sha_text(text: &str) -> Option<String> {
    let hash: String = text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase();
    (hash.len() == 64).then_some(hash)
}

/// API 没给 digest 时，读 Release 附带的 `.sha256` 小文件。
fn fetch_sha_file(proxy: Option<&str>) -> Option<String> {
    let url = format!("https://github.com/{REPO}/releases/latest/download/{ASSET}.sha256");
    let agent = crate::net::agent(Duration::from_secs(6), Duration::from_secs(10), proxy);
    let resp = agent
        .get(&url)
        .set("User-Agent", "lyricsfloat-updater")
        .call()
        .ok()?;
    let text = resp.into_string().ok()?;
    parse_sha_text(&text)
}

/// 官方下载地址 + 备用镜像（直连 GitHub 不通时走镜像）。
/// 下载内容仍用 GitHub API 提供的 SHA-256 校验，镜像无法替换成别的文件。
fn fixed_download_urls() -> Vec<String> {
    let official = format!("https://github.com/{REPO}/releases/latest/download/{ASSET}");
    let mut out = vec![official.clone()];
    for prefix in ["https://ghproxy.net/"] {
        out.push(format!("{prefix}{official}"));
    }
    out
}

/// 解析真实下载地址与文件校验信息。按代理候选顺序试，成功即停。
fn resolve_meta(
    routes: &[Option<String>],
    expected: Option<&str>,
) -> Result<(RemoteMeta, Option<String>), String> {
    let urls = fixed_download_urls();
    let mut last = String::from("连不上 GitHub");
    for proxy in routes {
        if CANCEL.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        for source in &urls {
            if CANCEL.load(Ordering::SeqCst) {
                return Err("已取消".into());
            }
            let agent =
                crate::net::agent(Duration::from_secs(6), Duration::from_secs(8), proxy.as_deref());
            let resp = match agent
                .get(source)
                .set("User-Agent", "lyricsfloat-updater")
                .set("Range", "bytes=0-0")
                .call()
            {
                Ok(r) => r,
                Err(ureq::Error::Status(404, _)) => {
                    last = "Release 里没有找到 LyricsFloat.exe".into();
                    continue;
                }
                Err(ureq::Error::Status(code, _)) => {
                    last = format!("GitHub 返回 {code}");
                    continue;
                }
                Err(e) => {
                    last = format!("连不上 GitHub：{e}");
                    continue;
                }
            };
            let status = resp.status();
            let ranges = status == 206;
            let size = if ranges {
                resp.header("Content-Range")
                    .and_then(content_range_total)
                    .or_else(|| resp.header("Content-Length").and_then(|s| s.parse().ok()))
                    .unwrap_or(0)
            } else {
                resp.header("Content-Length")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0)
            };
            let etag = resp.header("ETag").unwrap_or("").trim().to_string();
            let last_modified = resp.header("Last-Modified").unwrap_or("").trim().to_string();
            let url = resp.get_url().to_string();
            drop(resp);
            if size == 0 {
                last = "没有拿到文件大小".into();
                continue;
            }
            if size > MAX_BYTES {
                return Err("文件比预期大得多，已放弃下载".into());
            }
            let mut sha256 = String::new();
            let mut api_ver = String::new();
            if ranges {
                if let Some((v, d)) = fetch_release_asset(proxy.as_deref()) {
                    api_ver = v;
                    sha256 = d;
                }
                if sha256.is_empty() {
                    if let Some(d) = fetch_sha_file(proxy.as_deref()) {
                        sha256 = d;
                    }
                }
            }
            let version = expected
                .map(normalize_ver)
                .filter(|s| !s.is_empty())
                .unwrap_or(api_ver);
            if !source.starts_with("https://github.com/") {
                crate::logbuf::info(&format!(
                    "更新下载：官方线路不通，改用镜像 {}",
                    source.split('/').nth(2).unwrap_or("")
                ));
            }
            return Ok((
                RemoteMeta {
                    url,
                    size,
                    etag,
                    last_modified,
                    sha256,
                    version,
                    ranges,
                },
                proxy.clone(),
            ));
        }
    }
    Err(last)
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// 系统自带 curl.exe（Windows 10 1803+ / 11）：ureq 的 rustls 在部分网络下直连
/// GitHub 会卡在 TLS 握手/等待响应，而系统 curl 走 Schannel 往往正常，作为备用下载通道。
fn curl_exe() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:/Windows"));
    let p = root.join("System32").join("curl.exe");
    p.is_file().then_some(p)
}

fn apply_curl_proxy(cmd: &mut Command, proxy: Option<&str>) {
    if let Some(p) = proxy {
        cmd.arg("--proxy").arg(p);
    } else {
        cmd.arg("--noproxy").arg("*");
    }
}

fn curl_get_text(exe: &Path, url: &str, proxy: Option<&str>, timeout_s: u32) -> Option<String> {
    let mut cmd = Command::new(exe);
    cmd.args(["-sS", "-L", "--connect-timeout", "6", "--max-time"])
        .arg(timeout_s.to_string())
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_curl_proxy(&mut cmd, proxy);
    no_window(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

fn curl_fetch_meta_once(
    exe: &Path,
    dir: &Path,
    source: &str,
    proxy: Option<&str>,
) -> Result<RemoteMeta, String> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let stamp = format!(
        "{}_{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let hdr = dir.join(format!("curl_meta_{stamp}.hdr"));
    let body = dir.join(format!("curl_meta_{stamp}.bin"));
    let _ = fs::remove_file(&hdr);
    let _ = fs::remove_file(&body);
    let mut cmd = Command::new(exe);
    cmd.args([
        "-sS",
        "-L",
        "--connect-timeout",
        "6",
        "--max-time",
        "12",
        "-r",
        "0-0",
        "-D",
    ])
    .arg(&hdr)
    .arg("-o")
    .arg(&body)
    .args(["-w", "%{http_code}\n%{url_effective}"])
    .arg(source)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    apply_curl_proxy(&mut cmd, proxy);
    no_window(&mut cmd);
    let out = cmd
        .output()
        .map_err(|e| format!("无法启动系统下载通道：{e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let headers_text = fs::read_to_string(&hdr).unwrap_or_default();
    let _ = fs::remove_file(&hdr);
    let _ = fs::remove_file(&body);
    if !out.status.success() {
        return Err(if stderr.is_empty() {
            format!("系统下载通道退出码 {:?}", out.status.code())
        } else {
            stderr
        });
    }
    let mut lines = stdout.lines();
    let status: u16 = lines.next().unwrap_or("").trim().parse().unwrap_or(0);
    let final_url = lines.next().unwrap_or("").trim().to_string();
    if status == 404 {
        return Err("Release 里没有找到 LyricsFloat.exe".into());
    }
    if status != 200 && status != 206 {
        return Err(format!("GitHub 返回 {status}"));
    }
    let mut etag = String::new();
    let mut last_modified = String::new();
    let mut range_total: Option<u64> = None;
    let mut content_len: Option<u64> = None;
    for line in headers_text.lines() {
        if line.starts_with("HTTP/") {
            etag.clear();
            last_modified.clear();
            range_total = None;
            content_len = None;
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let val = v.trim();
            match k.trim().to_ascii_lowercase().as_str() {
                "content-range" => range_total = content_range_total(val),
                "content-length" => content_len = val.parse::<u64>().ok(),
                "etag" => etag = val.to_string(),
                "last-modified" => last_modified = val.to_string(),
                _ => {}
            }
        }
    }
    let ranges = status == 206;
    let size = range_total.or(content_len).unwrap_or(0);
    if size == 0 {
        return Err("没有拿到文件大小".into());
    }
    if size > MAX_BYTES {
        return Err("文件比预期大得多，已放弃下载".into());
    }
    if final_url.is_empty() {
        return Err("没有拿到下载地址".into());
    }
    Ok(RemoteMeta {
        url: final_url,
        size,
        etag,
        last_modified,
        sha256: String::new(),
        version: String::new(),
        ranges,
    })
}

/// 用系统 curl 解析下载元信息（与 ureq 版同结构，含镜像回退）。
fn curl_resolve_meta(
    exe: &Path,
    dir: &Path,
    routes: &[Option<String>],
    expected: Option<&str>,
) -> Result<(RemoteMeta, Option<String>), String> {
    let mut last = String::from("连不上 GitHub");
    let api_url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let sha_url = format!("https://github.com/{REPO}/releases/latest/download/{ASSET}.sha256");
    let urls = fixed_download_urls();
    for proxy in routes {
        if CANCEL.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        for source in &urls {
            if CANCEL.load(Ordering::SeqCst) {
                return Err("已取消".into());
            }
            match curl_fetch_meta_once(exe, dir, source, proxy.as_deref()) {
                Ok(mut meta) => {
                    let mut api_ver = String::new();
                    if meta.ranges {
                        if let Some(text) = curl_get_text(exe, &api_url, proxy.as_deref(), 12) {
                            if let Some((v, d)) = parse_release_asset_json(&text) {
                                api_ver = v;
                                meta.sha256 = d;
                            }
                        }
                        if meta.sha256.is_empty() {
                            if let Some(text) =
                                curl_get_text(exe, &sha_url, proxy.as_deref(), 10)
                            {
                                if let Some(d) = parse_sha_text(&text) {
                                    meta.sha256 = d;
                                }
                            }
                        }
                    }
                    meta.version = expected
                        .map(normalize_ver)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(api_ver);
                    if !source.starts_with("https://github.com/") {
                        crate::logbuf::info(&format!(
                            "系统下载通道：官方线路不通，改用镜像 {}",
                            source.split('/').nth(2).unwrap_or("")
                        ));
                    }
                    return Ok((meta, proxy.clone()));
                }
                Err(e) => {
                    last = e;
                }
            }
        }
    }
    Err(last)
}

/// 签名下载地址过期（403/410）时，只重新解析一次最终地址。
fn refresh_signed_url(routes: &[Option<String>]) -> Option<String> {
    let fixed = format!("https://github.com/{REPO}/releases/latest/download/{ASSET}");
    for proxy in routes {
        let agent = crate::net::agent(Duration::from_secs(8), Duration::from_secs(12), proxy.as_deref());
        if let Ok(resp) = agent
            .get(&fixed)
            .set("User-Agent", "lyricsfloat-updater")
            .set("Range", "bytes=0-0")
            .call()
        {
            let url = resp.get_url().to_string();
            if !url.is_empty() {
                return Some(url);
            }
        }
    }
    None
}

struct SharedDl {
    abort: AtomicBool,
    received: AtomicU64,
    err: Mutex<Option<String>>,
    url: Mutex<String>,
}

fn download_blocking(
    app: &AppHandle,
    expected: Option<String>,
    segments: Option<u32>,
) -> Result<String, String> {
    let routes = build_routes();
    crate::logbuf::info(&format!(
        "更新下载：候选线路 {:?}，分段设置 {}",
        routes
            .iter()
            .map(|o| o.as_deref().unwrap_or("直连"))
            .collect::<Vec<_>>(),
        segments.unwrap_or(1)
    ));

    let want_segments = segments.unwrap_or(1) as usize;
    let ureq_result = (|| -> Result<String, String> {
        let (meta, used_route) = resolve_meta(&routes, expected.as_deref())?;
        crate::logbuf::info(&format!(
            "更新下载：文件 {} 字节，Range={}，SHA-256={}，线路={}",
            meta.size,
            meta.ranges,
            if meta.sha256.is_empty() { "无" } else { &meta.sha256 },
            used_route.as_deref().unwrap_or("直连")
        ));

        // 拿不到大小或服务器不支持 Range：走单连接旧路径（无法断点续传，但保证能下）
        if !meta.ranges || meta.size == 0 {
            let mut ordered = Vec::new();
            if let Some(r) = &used_route {
                ordered.push(Some(r.clone()));
            }
            for r in &routes {
                if !ordered.contains(r) {
                    ordered.push(r.clone());
                }
            }
            return download_legacy_blocking(app, expected.as_deref(), &ordered);
        }

        let mut retry_routes = vec![used_route.clone()];
        for r in &routes {
            if !retry_routes.contains(r) {
                retry_routes.push(r.clone());
            }
        }
        download_segmented(
            app,
            &meta,
            expected.as_deref(),
            want_segments,
            &retry_routes,
            false,
        )
    })();

    match ureq_result {
        Ok(p) => Ok(p),
        Err(e) => {
            // 软件通道失败（典型：rustls 直连 GitHub CDN 卡 TLS 握手）时，
            // 换系统自带 curl（Schannel）再试一次，进度/分段仍沿用同一套文件与清单。
            let can_fallback = e.starts_with("网络错误") || e.contains("连不上 GitHub");
            if !can_fallback {
                return Err(e);
            }
            crate::logbuf::warn(&format!("软件下载通道失败，切换系统下载通道重试：{e}"));
            match download_with_curl(app, expected.as_deref(), want_segments) {
                Ok(p) => Ok(p),
                Err(ce) => {
                    crate::logbuf::warn(&format!("系统下载通道也失败：{ce}"));
                    Err(e)
                }
            }
        }
    }
}

fn download_with_curl(
    app: &AppHandle,
    expected: Option<&str>,
    want_segments: usize,
) -> Result<String, String> {
    let Some(exe) = curl_exe() else {
        return Err("系统没有可用的 curl.exe".into());
    };
    let dir = update_dir().ok_or_else(|| "没有可写的更新目录".to_string())?;
    let routes = build_routes();
    let (meta, used_route) = curl_resolve_meta(&exe, &dir, &routes, expected)?;
    crate::logbuf::info(&format!(
        "系统下载通道：文件 {} 字节，Range={}，SHA-256={}，线路={}",
        meta.size,
        meta.ranges,
        if meta.sha256.is_empty() { "无" } else { &meta.sha256 },
        used_route.as_deref().unwrap_or("直连")
    ));
    let mut retry_routes = vec![used_route.clone()];
    for r in &routes {
        if !retry_routes.contains(r) {
            retry_routes.push(r.clone());
        }
    }
    if !meta.ranges || meta.size == 0 {
        return curl_single_download(app, &exe, &meta, expected, &retry_routes);
    }
    download_segmented(app, &meta, expected, want_segments, &retry_routes, true)
}

/// 系统不支持 Range 时的单连接 curl 下载（无法续传）。
fn curl_single_download(
    app: &AppHandle,
    exe: &Path,
    meta: &RemoteMeta,
    expected: Option<&str>,
    routes: &[Option<String>],
) -> Result<String, String> {
    let dir = update_dir().ok_or_else(|| "没有可写的更新目录".to_string())?;
    let part = dir.join(PART);
    purge_partials(&dir);
    let started = Instant::now();
    let mut last = String::from("网络错误：下载失败");
    for route in routes {
        if CANCEL.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        let _ = fs::remove_file(&part);
        let mut cmd = Command::new(exe);
        cmd.args([
            "-sS",
            "-L",
            "--fail",
            "--connect-timeout",
            "8",
            "--speed-limit",
            "1024",
            "--speed-time",
            "20",
            "-o",
        ])
        .arg(&part)
        .arg(&meta.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        apply_curl_proxy(&mut cmd, route.as_deref());
        no_window(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last = format!("网络错误：无法启动系统下载通道：{e}");
                continue;
            }
        };
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let mut killed = false;
        let status = loop {
            if CANCEL.load(Ordering::SeqCst) {
                let _ = child.kill();
                killed = true;
            }
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {
                    if last_emit.elapsed() >= Duration::from_millis(120) {
                        last_emit = Instant::now();
                        let got = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                        let _ = app.emit(
                            "update-progress",
                            Progress {
                                received: got.min(meta.size),
                                total: meta.size,
                                percent: ((got.min(meta.size)) * 100 / meta.size.max(1)) as u32,
                            },
                        );
                    }
                    thread::sleep(Duration::from_millis(60));
                }
                Err(_) => break None,
            }
        };
        let ok = status.map(|s| s.success()).unwrap_or(false);
        if killed || CANCEL.load(Ordering::SeqCst) {
            let _ = fs::remove_file(&part);
            return Err("已取消".into());
        }
        if ok && fs::metadata(&part).map(|m| m.len()).unwrap_or(0) == meta.size {
            return finalize_download(&dir, &part, meta.size, expected, started);
        }
        let _ = fs::remove_file(&part);
        last = format!(
            "网络错误：下载中断（退出码 {:?}）",
            status.and_then(|s| s.code())
        );
        crate::logbuf::warn(&format!(
            "系统下载通道失败（{}）：{last}",
            route.as_deref().unwrap_or("直连")
        ));
    }
    Err(last)
}

fn download_segmented(
    app: &AppHandle,
    meta: &RemoteMeta,
    expected: Option<&str>,
    want_segments: usize,
    routes: &[Option<String>],
    use_curl: bool,
) -> Result<String, String> {
    let dir = update_dir().ok_or_else(|| "没有可写的更新目录".to_string())?;
    let total = meta.size;
    let mut n = want_segments.clamp(1, 8);
    let max_n = (total / MIN_SEG_BYTES).max(1) as usize;
    if n > max_n {
        n = max_n;
    }
    let seg_size = (total + n as u64 - 1) / n as u64;
    let started = Instant::now();
    let cur = Manifest {
        version: meta.version.clone(),
        size: total,
        etag: meta.etag.clone(),
        last_modified: meta.last_modified.clone(),
        sha256: meta.sha256.clone(),
        segments: n,
        seg_size,
    };

    // 判断旧清单还能不能用：版本、大小、分段布局与 ETag/Last-Modified 都对得上才续传
    let mut resumed = false;
    if let Some(old) = read_manifest(&dir) {
        let same_ver = if !old.version.is_empty() && !cur.version.is_empty() {
            ver_cmp(&old.version, &cur.version) == std::cmp::Ordering::Equal
        } else {
            old.version == cur.version
        };
        let same_layout = old.size == cur.size && old.segments == cur.segments && old.seg_size == cur.seg_size;
        let same_validator = if !old.etag.is_empty() || !cur.etag.is_empty() {
            old.etag == cur.etag
        } else {
            old.last_modified == cur.last_modified
        };
        let same_sha = old.sha256.is_empty() || cur.sha256.is_empty() || old.sha256 == cur.sha256;
        if same_ver && same_layout && same_validator && same_sha {
            resumed = true;
            // 旧版分段数比现在多：清掉多出来的分段
            for i in n..old.segments {
                let _ = fs::remove_file(seg_path(&dir, i));
            }
        }
    }
    if !resumed {
        purge_partials(&dir);
    }
    write_manifest(&dir, &cur);

    // 已有进度（以各分段文件实际长度为准，过大截回去）
    let mut initial: u64 = 0;
    for i in 0..n {
        let start = i as u64 * seg_size;
        let end = ((i as u64 + 1) * seg_size).min(total);
        let seg_len = end.saturating_sub(start);
        let p = seg_path(&dir, i);
        let len = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        if len > seg_len {
            if let Ok(f) = OpenOptions::new().write(true).open(&p) {
                let _ = f.set_len(seg_len);
            }
            initial += seg_len;
        } else {
            initial += len;
        }
    }
    if resumed && initial > 0 {
        crate::logbuf::info(&format!(
            "更新下载断点续传：已有 {initial}/{total} 字节（{}%）",
            initial * 100 / total.max(1)
        ));
    }

    let emit = |received: u64| {
        let _ = app.emit(
            "update-progress",
            Progress {
                received,
                total,
                percent: ((received.min(total)) * 100 / total.max(1)) as u32,
            },
        );
    };
    emit(initial);

    let shared = Arc::new(SharedDl {
        abort: AtomicBool::new(false),
        received: AtomicU64::new(initial),
        err: Mutex::new(None),
        url: Mutex::new(meta.url.clone()),
    });

    let mut handles = Vec::new();
    for i in 0..n {
        let start = i as u64 * seg_size;
        let end = ((i as u64 + 1) * seg_size).min(total);
        if start >= end {
            continue;
        }
        let path = seg_path(&dir, i);
        let routes2 = routes.to_vec();
        let sh = shared.clone();
        handles.push(thread::spawn(move || {
            let res = if use_curl {
                download_one_segment_curl(i, start, end, &path, &routes2, &sh)
            } else {
                download_one_segment(i, start, end, &path, &routes2, &sh)
            };
            if let Err(e) = res {
                if let Ok(mut g) = sh.err.lock() {
                    if g.is_none() {
                        *g = Some(e);
                    }
                }
                sh.abort.store(true, Ordering::SeqCst);
            }
        }));
    }

    // 主线程盯进度、取消与卡死；期间每 120ms 推一次进度
    let mut last_received = initial;
    let mut last_move = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    loop {
        if CANCEL.load(Ordering::SeqCst) {
            shared.abort.store(true, Ordering::SeqCst);
        }
        let rec = shared.received.load(Ordering::SeqCst);
        if rec != last_received {
            last_received = rec;
            last_move = Instant::now();
        }
        let done_all = handles.iter().all(|h| h.is_finished());
        if !done_all && last_move.elapsed() > STALL_WAIT {
            if let Ok(mut g) = shared.err.lock() {
                if g.is_none() {
                    *g = Some("网络错误：下载超时".into());
                }
            }
            shared.abort.store(true, Ordering::SeqCst);
            break;
        }
        if last_emit.elapsed() >= Duration::from_millis(120) || done_all {
            last_emit = Instant::now();
            emit(rec);
        }
        if done_all {
            break;
        }
        thread::sleep(Duration::from_millis(60));
    }
    for h in handles {
        let _ = h.join();
    }
    let rec = shared.received.load(Ordering::SeqCst);
    emit(rec);

    if CANCEL.load(Ordering::SeqCst) {
        purge_partials(&dir);
        return Err("已取消".into());
    }
    if let Some(e) = shared.err.lock().ok().and_then(|g| g.clone()) {
        if e == "已取消" {
            purge_partials(&dir);
            return Err("已取消".into());
        }
        crate::logbuf::warn(&format!("更新下载中断（保留进度 {rec}/{total}）：{e}"));
        let msg = if e.starts_with("网络错误") {
            e
        } else {
            format!("网络错误：{e}")
        };
        return Err(format!("{msg}（已下载 {rec} 字节，可重试继续）"));
    }
    if rec < total {
        return Err(format!(
            "网络错误：下载未完成（{rec}/{total} 字节），可重试继续"
        ));
    }

    // 合并分段并校验
    let part = dir.join(PART);
    let mut out = File::create(&part).map_err(|e| format!("写入失败：{e}"))?;
    for i in 0..n {
        let start = i as u64 * seg_size;
        let end = ((i as u64 + 1) * seg_size).min(total);
        let seg_len = end.saturating_sub(start);
        let p = seg_path(&dir, i);
        let mut f = match File::open(&p) {
            Ok(f) => f,
            Err(e) => {
                purge_partials(&dir);
                return Err(format!("分段文件丢失：{e}"));
            }
        };
        match std::io::copy(&mut f, &mut out) {
            Ok(copied) if copied == seg_len => {}
            _ => {
                drop(out);
                purge_partials(&dir);
                return Err("文件不完整，已删除已下载文件，请重新下载".into());
            }
        }
    }
    drop(out);
    let merged = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if merged != total {
        purge_partials(&dir);
        return Err("文件大小不一致，已删除已下载文件，请重新下载".into());
    }
    if !cur.sha256.is_empty() {
        let bytes = match fs::read(&part) {
            Ok(b) => b,
            Err(e) => {
                purge_partials(&dir);
                return Err(format!("读取下载文件失败：{e}"));
            }
        };
        let got = crate::ncm_enhance::hex_lower(&crate::ncm_enhance::sha256(&bytes));
        if !got.eq_ignore_ascii_case(&cur.sha256) {
            crate::logbuf::warn(&format!(
                "更新文件校验失败：期望 {}，实际 {}",
                cur.sha256, got
            ));
            purge_partials(&dir);
            return Err("文件校验失败（SHA-256 不一致），已删除已下载文件，请重新下载".into());
        }
        crate::logbuf::info("更新文件 SHA-256 校验通过");
    }

    finalize_download(&dir, &part, total, expected, started)
}

fn download_one_segment(
    idx: usize,
    start: u64,
    end: u64,
    path: &Path,
    routes: &[Option<String>],
    shared: &Arc<SharedDl>,
) -> Result<(), String> {
    let seg_len = end.saturating_sub(start);
    if seg_len == 0 {
        return Ok(());
    }
    let mut attempts: u32 = 0;
    loop {
        if CANCEL.load(Ordering::SeqCst) || shared.abort.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        let mut len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len > seg_len {
            if let Ok(f) = OpenOptions::new().write(true).open(path) {
                let _ = f.set_len(seg_len);
            }
            len = seg_len;
        }
        if len >= seg_len {
            return Ok(());
        }
        let route = &routes[(attempts as usize) % routes.len()];
        let agent =
            crate::net::agent(Duration::from_secs(8), Duration::from_secs(6), route.as_deref());
        let req_start = start + len;
        let req_end = end - 1;
        let url = shared.url.lock().map(|g| g.clone()).unwrap_or_default();
        let result: Result<(), String> = (|| {
            let resp = agent
                .get(&url)
                .set("User-Agent", "lyricsfloat-updater")
                .set("Range", &format!("bytes={req_start}-{req_end}"))
                .call()
                .map_err(|e| match e {
                    ureq::Error::Status(code, _) => format!("HTTP {code}"),
                    other => format!("连不上服务器：{other}"),
                })?;
            let status = resp.status();
            if status != 206 && !(status == 200 && req_start == 0 && len == 0) {
                return Err(format!("服务器不支持断点续传（HTTP {status}）"));
            }
            if let Some(cr) = resp.header("Content-Range") {
                let want = format!("bytes {req_start}-");
                if !cr.starts_with(&want) {
                    return Err(format!("返回的数据范围不对（{cr}）"));
                }
            }
            let mut reader = resp.into_reader();
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| format!("写入失败：{e}"))?;
            let mut cur = len;
            let mut buf = vec![0u8; 128 * 1024];
            loop {
                if CANCEL.load(Ordering::SeqCst) || shared.abort.load(Ordering::SeqCst) {
                    return Err("已取消".into());
                }
                let n = reader
                    .read(&mut buf)
                    .map_err(|e| format!("下载中断：{e}"))?;
                if n == 0 {
                    break;
                }
                if cur + n as u64 > seg_len {
                    return Err("返回的数据比请求的范围多".into());
                }
                file.write_all(&buf[..n])
                    .map_err(|e| format!("写入失败：{e}"))?;
                cur += n as u64;
                shared.received.fetch_add(n as u64, Ordering::SeqCst);
                if cur >= seg_len {
                    return Ok(());
                }
            }
            if cur >= seg_len {
                Ok(())
            } else {
                Err(format!("连接提前结束（已下 {cur}/{seg_len}）"))
            }
        })();
        match result {
            Ok(()) => return Ok(()),
            Err(e) => {
                if e == "已取消" || CANCEL.load(Ordering::SeqCst) || shared.abort.load(Ordering::SeqCst) {
                    return Err("已取消".into());
                }
                // 签名地址过期：换一个最终地址再试
                if e.contains("HTTP 403") || e.contains("HTTP 410") {
                    if let Some(u) = refresh_signed_url(routes) {
                        if let Ok(mut g) = shared.url.lock() {
                            *g = u;
                        }
                    }
                }
                attempts += 1;
                crate::logbuf::warn(&format!(
                    "更新分片 {} 第 {} 次失败（{}）：{}",
                    idx + 1,
                    attempts,
                    route.as_deref().unwrap_or("直连"),
                    e
                ));
                if attempts >= SEG_ATTEMPTS {
                    return Err(e);
                }
                thread::sleep(Duration::from_millis(400 * attempts as u64));
            }
        }
    }
}

fn append_tmp_to_seg(tmp: &Path, seg: &Path, max_extra: u64) -> Result<u64, String> {
    if !tmp.is_file() {
        return Ok(0);
    }
    let src = File::open(tmp).map_err(|e| format!("读取临时分片失败：{e}"))?;
    let mut dst = OpenOptions::new()
        .create(true)
        .append(true)
        .open(seg)
        .map_err(|e| format!("写入失败：{e}"))?;
    let mut limited = src.take(max_extra);
    let n = std::io::copy(&mut limited, &mut dst).map_err(|e| format!("写入失败：{e}"))?;
    drop(dst);
    let _ = fs::remove_file(tmp);
    Ok(n)
}

/// 用系统 curl 下载单个分片：每次尝试把 curl 输出写到临时文件，
/// 结束后（无论成功失败）把已到的字节追加进分段文件，下次从新位置继续。
fn download_one_segment_curl(
    idx: usize,
    start: u64,
    end: u64,
    path: &Path,
    routes: &[Option<String>],
    shared: &Arc<SharedDl>,
) -> Result<(), String> {
    let exe = curl_exe().ok_or_else(|| "系统没有可用的 curl.exe".to_string())?;
    let seg_len = end.saturating_sub(start);
    if seg_len == 0 {
        return Ok(());
    }
    let mut attempts: u32 = 0;
    loop {
        if CANCEL.load(Ordering::SeqCst) || shared.abort.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        let mut len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len > seg_len {
            if let Ok(f) = OpenOptions::new().write(true).open(path) {
                let _ = f.set_len(seg_len);
            }
            len = seg_len;
        }
        if len >= seg_len {
            return Ok(());
        }
        let route = &routes[(attempts as usize) % routes.len()];
        let req_start = start + len;
        let req_end = end - 1;
        let url = shared.url.lock().map(|g| g.clone()).unwrap_or_default();
        let tmp = path.with_file_name(format!(
            "{}.curl",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("part")
        ));
        let _ = fs::remove_file(&tmp);
        let mut cmd = Command::new(&exe);
        cmd.args([
            "-sS",
            "-L",
            "--fail",
            "--connect-timeout",
            "8",
            "--speed-limit",
            "1024",
            "--speed-time",
            "20",
            "-r",
        ])
        .arg(format!("{req_start}-{req_end}"))
        .arg("-o")
        .arg(&tmp)
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        apply_curl_proxy(&mut cmd, route.as_deref());
        no_window(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                attempts += 1;
                crate::logbuf::warn(&format!("启动 curl 分片 {} 失败：{e}", idx + 1));
                if attempts >= SEG_ATTEMPTS {
                    return Err(format!("无法启动系统下载通道：{e}"));
                }
                thread::sleep(Duration::from_millis(400 * attempts as u64));
                continue;
            }
        };
        let mut tracked = 0u64;
        let mut killed = false;
        let exit_status = loop {
            if CANCEL.load(Ordering::SeqCst) || shared.abort.load(Ordering::SeqCst) {
                let _ = child.kill();
                killed = true;
                let _ = child.wait();
                break None;
            }
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {
                    let sz = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                    if sz > tracked {
                        shared.received.fetch_add(sz - tracked, Ordering::SeqCst);
                        tracked = sz;
                    }
                    thread::sleep(Duration::from_millis(80));
                }
                Err(_) => break None,
            }
        };
        let stderr_text = child
            .stderr
            .take()
            .and_then(|mut e| {
                let mut s = String::new();
                let _ = e.read_to_string(&mut s);
                Some(s.trim().to_string())
            })
            .unwrap_or_default();
        let room = seg_len.saturating_sub(len);
        let appended = append_tmp_to_seg(&tmp, path, room).unwrap_or(0);
        if appended > tracked {
            shared.received.fetch_add(appended - tracked, Ordering::SeqCst);
        }
        let cur_len = fs::metadata(path).map(|m| m.len()).unwrap_or(0).min(seg_len);
        if killed || CANCEL.load(Ordering::SeqCst) || shared.abort.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        if exit_status.map(|s| s.success()).unwrap_or(false) && cur_len >= seg_len {
            return Ok(());
        }
        attempts += 1;
        crate::logbuf::warn(&format!(
            "系统下载通道分片 {} 第 {} 次失败（{}，已下 {cur_len}/{seg_len}）：退出码 {:?} {}",
            idx + 1,
            attempts,
            route.as_deref().unwrap_or("直连"),
            exit_status.and_then(|s| s.code()),
            stderr_text
        ));
        if attempts >= SEG_ATTEMPTS {
            return Err(format!(
                "系统下载通道中断（退出码 {:?}）",
                exit_status.and_then(|s| s.code())
            ));
        }
        thread::sleep(Duration::from_millis(400 * attempts as u64));
    }
}

/// 单连接旧路径（服务器不支持 Range 时）。无法续传，出错会删掉半截文件。
fn download_legacy_blocking(
    app: &AppHandle,
    expected: Option<&str>,
    routes: &[Option<String>],
) -> Result<String, String> {
    let mut last = String::from("网络错误：下载失败");
    for proxy in routes {
        if CANCEL.load(Ordering::SeqCst) {
            return Err("已取消".into());
        }
        match download_once(app, proxy.as_deref(), expected) {
            Ok(p) => return Ok(p),
            Err(e) => {
                if e == "已取消" {
                    return Err(e);
                }
                crate::logbuf::warn(&format!(
                    "更新下载失败（{}）：{e}",
                    proxy.as_deref().unwrap_or("直连")
                ));
                last = e;
                if !routes.is_empty() {
                    let _ = app.emit(
                        "update-progress",
                        Progress {
                            received: 0,
                            total: 0,
                            percent: 0,
                        },
                    );
                }
            }
        }
    }
    Err(last)
}

fn download_once(
    app: &AppHandle,
    proxy: Option<&str>,
    expected: Option<&str>,
) -> Result<String, String> {
    let dir = update_dir().ok_or_else(|| "没有可写的更新目录".to_string())?;
    let part = dir.join(PART);
    let url = format!("https://github.com/{REPO}/releases/latest/download/{ASSET}");

    let agent = crate::net::agent(Duration::from_secs(10), Duration::from_secs(20), proxy);
    let resp = agent
        .get(&url)
        .set("User-Agent", "lyricsfloat-updater")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(404, _) => "Release 里没有找到 LyricsFloat.exe".to_string(),
            ureq::Error::Status(code, _) => format!("GitHub 返回 {code}"),
            other => format!("网络错误：连不上 GitHub：{other}"),
        })?;

    let total = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if total > MAX_BYTES {
        return Err("文件比预期大得多，已放弃下载".into());
    }

    let mut reader = resp.into_reader();
    let mut file = fs::File::create(&part).map_err(|e| format!("写入失败：{e}"))?;
    let mut buf = vec![0u8; 128 * 1024];
    let mut got: u64 = 0;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let started = Instant::now();

    loop {
        if CANCEL.load(Ordering::SeqCst) {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err("已取消".into());
        }
        if started.elapsed() > MAX_WAIT {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err("网络错误：下载超时，请稍后重试".into());
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(&part);
                return Err(format!("网络错误：下载中断：{e}"));
            }
        };
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入失败：{e}"))?;
        got += n as u64;
        if got > MAX_BYTES {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err("文件比预期大得多，已放弃下载".into());
        }
        if last_emit.elapsed() >= Duration::from_millis(120) {
            last_emit = Instant::now();
            let _ = app.emit(
                "update-progress",
                Progress {
                    received: got,
                    total,
                    percent: if total > 0 {
                        ((got.min(total)) * 100 / total) as u32
                    } else {
                        0
                    },
                },
            );
        }
    }
    drop(file);
    finalize_download(&dir, &part, got, expected, started)
}

/// 校验合并/单连接下好的文件，通过就改名成暂存安装包并写入版本号。
/// 任何校验失败都会删掉已下载文件（分段/清单一起清），避免把坏包留成“已下载”。
fn finalize_download(
    dir: &Path,
    part: &Path,
    got: u64,
    expected: Option<&str>,
    started: Instant,
) -> Result<String, String> {
    let fail = |msg: String| -> Result<String, String> {
        purge_partials(dir);
        Err(msg)
    };
    if got < MIN_BYTES {
        return fail(format!("下载不完整（只有 {got} 字节）"));
    }
    if !looks_like_exe(part) {
        return fail("下载的内容不是可执行文件".into());
    }

    // 真正跑一下它，问它自己是哪个版本：这既能确认文件没坏，
    // 也能挡住"Release 里放错了旧文件"这种事故。
    let Some(ver) = probe_version(part) else {
        return fail("下载的程序打不开，请稍后重试".into());
    };
    if ver_cmp(&ver, APP_VERSION) != std::cmp::Ordering::Greater {
        return fail(format!("下载到的版本是 {ver}，不比当前新"));
    }
    if let Some(want) = expected {
        let want = want.trim();
        if !want.is_empty() && ver_cmp(want, &ver) != std::cmp::Ordering::Equal {
            return fail(format!(
                "下载到的版本是 {ver}，与最新版 {want} 不一致，已删除，请重新下载"
            ));
        }
    }

    let final_path = dir.join(STAGED);
    let _ = fs::remove_file(&final_path);
    if let Err(e) = fs::rename(part, &final_path) {
        return fail(format!("保存失败：{e}"));
    }
    let meta = StagedMeta { version: ver.clone() };
    if let Ok(text) = serde_json::to_string(&meta) {
        let _ = fs::write(dir.join(STAGED_META), text);
    }
    // 安装包已就位，断点续传的清单与分段可以清掉了
    purge_partials(dir);
    // 顺手清掉历史遗留的旧安装包
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p != final_path
                && p.extension()
                    .map(|x| x.eq_ignore_ascii_case("exe") || x == "part")
                    .unwrap_or(false)
            {
                let _ = fs::remove_file(p);
            }
        }
    }
    crate::logbuf::info(&format!(
        "更新下载完成：{ver}（{got} 字节，{:.1} 秒）",
        started.elapsed().as_secs_f64()
    ));
    Ok(final_path.to_string_lossy().to_string())
}

/// PE 文件头：MZ + e_lfanew 处是 `PE\0\0`。截断/HTML 错误页都能被这一步挡住。
fn looks_like_exe(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return false;
    }
    let off = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    off + 4 <= bytes.len() && &bytes[off..off + 4] == b"PE\0\0"
}

/// 让刚下好的 exe 自己报版本（`--probe-version <文件>`），失败返回 None。
fn probe_version(exe: &Path) -> Option<String> {
    let out = exe.with_extension("ver");
    let _ = fs::remove_file(&out);
    let ok = Command::new(exe)
        .arg("--probe-version")
        .arg(&out)
        .spawn()
        .ok()?
        .wait()
        .ok()?
        .success();
    if !ok {
        return None;
    }
    let text = fs::read_to_string(&out).ok()?;
    let _ = fs::remove_file(&out);
    let v = text.trim().to_string();
    (!v.is_empty()).then_some(v)
}

// ---------------------------------------------------------------- 替换

/// 入口拦截：`--probe-version <文件>` 写出版本号就退出。
pub fn handle_probe_args(args: &[String]) -> bool {
    let Some(pos) = args.iter().position(|a| a == "--probe-version") else {
        return false;
    };
    if let Some(target) = args.get(pos + 1) {
        let _ = fs::write(target, APP_VERSION);
    }
    true
}

/// 替换过程的流水账，写在更新目录里；出问题让用户把 apply.log 发过来就能定位。
fn trace(msg: &str) {
    let Some(dir) = update_dir() else {
        return;
    };
    let path = dir.join("apply.log");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{stamp}] {msg}\n");
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// 入口拦截：`--apply-update <旧exe> <旧pid>` 负责等旧进程退出并替换。
/// 返回 true 表示"这个进程到此为止，不要初始化 Tauri"。
///
/// 顺序特意是「先换文件、再等退出、最后启动」：
/// 旧进程还活着时 exe 是锁住的，但**改名是允许的** —— 先把它挪成 .old，
/// 目标路径就空出来了，新 exe 立刻能写进去；写完再等旧进程真的退出，
/// 否则新实例会撞上单实例互斥。
pub fn handle_apply_args(args: &[String]) -> bool {
    let Some(pos) = args.iter().position(|a| a == "--apply-update") else {
        return false;
    };
    let (Some(old), Some(pid)) = (
        args.get(pos + 1).map(String::as_str),
        args.get(pos + 2).and_then(|s| s.parse::<u32>().ok()),
    ) else {
        return true;
    };
    let old_path = Path::new(old);
    trace(&format!("开始：old={old} pid={pid}"));

    let Ok(me) = std::env::current_exe() else {
        trace("拿不到自身路径，放弃");
        return true;
    };
    let bak = old_path.with_extension("exe.old");

    // 1) 旧 exe 改名让位（运行中也允许改名）
    let _ = fs::remove_file(&bak);
    let renamed = fs::rename(old_path, &bak).is_ok();
    trace(&format!("旧 exe 改名：{renamed}"));

    // 2) 把新 exe 写到原路径，杀软偶尔占文件，多试几次
    let mut written = false;
    for _ in 0..20 {
        if fs::copy(&me, old_path).is_ok() {
            written = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    // 大小不一致等于没写成功（半截文件），按失败处理
    if written {
        let a = fs::metadata(old_path).map(|m| m.len()).unwrap_or(0);
        let b = fs::metadata(&me).map(|m| m.len()).unwrap_or(1);
        written = a > 0 && a == b;
    }
    trace(&format!("写入新 exe：{written}"));

    // 3) 等旧进程退出：它还占着单实例互斥，早启动只会被挡回来
    let exited = wait_exit(pid, Duration::from_secs(20));
    trace(&format!("旧进程退出：{exited}"));

    if !written || !exited {
        // 没换成：把旧的放回去（旧进程还在跑的话，下次启动也不会看到半个文件）
        if renamed {
            let _ = fs::remove_file(old_path);
            let _ = fs::rename(&bak, old_path);
        }
        trace("回滚旧版本");
        if exited {
            let _ = Command::new(old_path).spawn();
        }
        return true;
    }

    // 4) 启动新版本（带 --updated：让新实例把设置页摆出来，用户能直接看到版本号），
    //    然后把自己（暂存安装包）删掉
    match Command::new(old_path).arg("--updated").spawn() {
        Ok(_) => trace("已启动新版本"),
        Err(e) => trace(&format!("启动失败：{e}")),
    }
    let _ = fs::remove_file(&me);
    let _ = fs::remove_file(&bak);
    true
}

/// 这个进程还在不在。拿不到句柄就当它已经没了（更新后被拉起的实例要靠它
/// 判断"旧版本是不是退干净了"）。
#[cfg(windows)]
pub(crate) fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn process_alive(_pid: u32) -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn wait_exit(pid: u32, limit: Duration) -> bool {
    let start = Instant::now();
    loop {
        if !process_alive(pid) {
            return true;
        }
        if start.elapsed() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(not(windows))]
pub(crate) fn wait_exit(_pid: u32, _limit: Duration) -> bool {
    true
}

/// 启动时清掉上次留下的备份和半截文件。
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let bak = exe.with_extension("exe.old");
            let _ = fs::remove_file(bak);
            if let Ok(entries) = fs::read_dir(dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.extension().map(|x| x == "ver").unwrap_or(false) {
                        let _ = fs::remove_file(p);
                    }
                }
            }
        }
    }
    if let Some(dir) = update_dir() {
        // 更新目录里留着的安装包不一定是垃圾：用户下好了没来得及装、或者装到一半
        // 关过软件，那份就是"已下载"。版本号在旁挂 json 里，比当前新的就留着并
        // 重新登记成 READY —— 否则每次重启都得重下一遍。
        let staged = dir.join(STAGED);
        let mut revived = false;
        if staged.is_file() {
            if let Some(meta) = read_staged_meta(&dir) {
                if ver_cmp(&meta.version, APP_VERSION) == std::cmp::Ordering::Greater
                    && looks_like_exe(&staged)
                {
                    if let Ok(mut g) = READY.lock() {
                        *g = Some(staged.to_string_lossy().to_string());
                    }
                    revived = true;
                }
            }
        }
        if !revived {
            let _ = fs::remove_file(&staged);
            let _ = fs::remove_file(dir.join(STAGED_META));
        }
        // 续传清单还在、且版本比当前新：保留分段；否则把旧 .part/清单全清掉。
        // 合并半成品总是清掉（只有验收通过才会成为 STAGED）。
        let manifest = read_manifest(&dir);
        let keep_partial = manifest
            .as_ref()
            .map(|m| !m.version.is_empty() && ver_cmp(&m.version, APP_VERSION) == std::cmp::Ordering::Greater)
            .unwrap_or(false);
        let keep_n = manifest.as_ref().map(|m| m.segments).unwrap_or(0);
        let _ = fs::remove_file(dir.join(PART));
        if !keep_partial {
            let _ = fs::remove_file(manifest_path(&dir));
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if name == STAGED || name == STAGED_META || name == MANIFEST {
                    continue;
                }
                if name.starts_with("curl_meta_") {
                    let _ = fs::remove_file(&p);
                    continue;
                }
                if let Some(rest) = name.strip_prefix(&format!("{PART}.")) {
                    let keep = keep_partial
                        && rest
                            .parse::<usize>()
                            .map(|i| i < keep_n)
                            .unwrap_or(false);
                    if !keep {
                        let _ = fs::remove_file(p);
                    }
                    continue;
                }
                let stale = p
                    .extension()
                    .map(|x| x == "part" || x.eq_ignore_ascii_case("exe"))
                    .unwrap_or(false);
                if stale {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }
    // 换文件时留下的 `*.exe.old` 备份：新版本已经跑起来了，备份没用了
    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            if let Ok(entries) = fs::read_dir(dir) {
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().to_lowercase();
                    if name.ends_with(".exe.old") {
                        let _ = fs::remove_file(e.path());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_total_parses() {
        assert_eq!(content_range_total("bytes 0-0/5723648"), Some(5723648));
        assert_eq!(content_range_total("bytes 100-199/*"), None);
        assert_eq!(content_range_total("garbage"), None);
    }

    #[test]
    fn segment_layout_covers_all_bytes() {
        let total = 5_723_648u64;
        for n in 1usize..=8 {
            let seg = (total + n as u64 - 1) / n as u64;
            let mut covered = 0u64;
            for i in 0..n {
                let s = i as u64 * seg;
                let e = ((i as u64 + 1) * seg).min(total);
                assert!(s <= e);
                covered += e.saturating_sub(s);
            }
            assert_eq!(covered, total);
        }
    }





    #[test]
    fn normalize_version_strips_v() {
        assert_eq!(normalize_ver(" v26.12_54 "), "26.12_54");
        assert_eq!(normalize_ver("26.12_54"), "26.12_54");
    }
}
