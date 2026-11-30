//! 出网用的 HTTP agent：把系统代理接上。
//!
//! 浏览器能秒开 GitHub 的下载链接、客户端却卡在 0%，差别就在代理：
//! 浏览器读系统代理设置，ureq 默认直连。所以这里主动读一次系统代理，
//! 有就走代理，没有就直连；调用方还会在失败时换另一条路重试。
//!
//! 读代理用 `reg query`（HKCU 不需要权限，输出格式稳定），
//! 比手写注册表 FFI 少一层出错的可能。

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::time::Duration;

/// 子进程不要弹控制台窗口
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const IE_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";

/// 建一个带超时的 agent。`proxy` 为空表示直连。
pub fn agent(connect: Duration, read: Duration, proxy: Option<&str>) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(connect)
        .timeout_read(read);
    if let Some(url) = proxy {
        match ureq::Proxy::new(url) {
            Ok(p) => b = b.proxy(p),
            Err(e) => crate::logbuf::warn(&format!("代理地址不可用（{url}）：{e}")),
        }
    }
    b.build()
}

/// 候选代理：环境变量优先，其次系统代理。返回去重后的地址列表，可能为空（只有直连）。
pub fn proxy_candidates() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(v) = std::env::var(k) {
            let v = v.trim();
            if !v.is_empty() {
                out.push(with_scheme(v));
                break;
            }
        }
    }
    if let Some(p) = system_proxy() {
        if !out.iter().any(|x| x == &p) {
            out.push(p);
        }
    }
    out
}

fn with_scheme(s: &str) -> String {
    if s.contains("://") {
        s.to_string()
    } else {
        format!("http://{s}")
    }
}

fn reg_query_values() -> Option<String> {
    let out = Command::new("reg")
        .args(["query", IE_KEY])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // reg.exe 输出的是系统代码页，键值都是 ASCII，按字节丢非 ASCII 即可
    let text: String = out
        .stdout
        .iter()
        .map(|&b| if b < 0x80 { b as char } else { ' ' })
        .collect();
    Some(text)
}

fn system_proxy() -> Option<String> {
    let text = reg_query_values()?;

    let mut enable = false;
    let mut server = String::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        match cols[0] {
            "ProxyEnable" => {
                // REG_DWORD 显示成 0x1 / 0x0
                enable = cols.iter().any(|c| *c == "0x1");
            }
            "ProxyServer" => server = cols[cols.len() - 1].to_string(),
            _ => {}
        }
    }
    if !enable || server.trim().is_empty() {
        return None;
    }
    pick_from_server(server.trim())
}

/// `127.0.0.1:7890` 或 `http=...;https=...` 两种写法都处理，优先 https。
fn pick_from_server(text: &str) -> Option<String> {
    let mut http_addr: Option<String> = None;
    for part in text.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('=') {
            Some((proto, addr)) => {
                let proto = proto.trim().to_ascii_lowercase();
                let addr = addr.trim();
                if addr.is_empty() {
                    continue;
                }
                if proto == "https" {
                    return Some(with_scheme(addr));
                }
                if proto == "http" {
                    http_addr.get_or_insert_with(|| with_scheme(addr));
                }
            }
            None => return Some(with_scheme(part)),
        }
    }
    http_addr
}
