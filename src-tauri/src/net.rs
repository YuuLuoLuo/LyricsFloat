//! 出网用的 HTTP agent：手动接上系统代理。
//!
//! ureq 不会自己读 Windows 的 Internet 设置，而 GitHub 的下载域名在部分网络下
//! 必须走本地代理才通 —— 浏览器能打开、软件里却卡在 0%，原因通常就在这里。
//!
//! 顺序：环境变量（HTTPS_PROXY 等）优先，其次读注册表里的 WinINET 代理。

use std::time::Duration;

/// 建一个带超时的 agent。`read` 是单次读的超时，卡住的连接会在这个时间内报错退出。
pub fn agent(connect: Duration, read: Duration) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(connect)
        .timeout_read(read);
    if let Some(url) = proxy_url() {
        match ureq::Proxy::new(&url) {
            Ok(p) => b = b.proxy(p),
            Err(e) => crate::logbuf::warn(&format!("代理地址不可用（{url}）：{e}")),
        }
    }
    b.build()
}

fn proxy_url() -> Option<String> {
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
                return Some(with_scheme(v));
            }
        }
    }
    system_proxy()
}

fn with_scheme(s: &str) -> String {
    if s.contains("://") {
        s.to_string()
    } else {
        format!("http://{s}")
    }
}

#[cfg(windows)]
fn system_proxy() -> Option<String> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_VALUE_TYPE,
    };

    let sub = HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, &sub, 0, KEY_READ, &mut key).is_err() {
            return None;
        }

        // ProxyEnable：0 表示"直连"，此时就算填了地址也不用
        let mut enable: u32 = 0;
        let mut size = 4u32;
        let mut ty = REG_VALUE_TYPE::default();
        let name = HSTRING::from("ProxyEnable");
        let got = RegQueryValueExW(
            key,
            &name,
            None,
            Some(&mut ty),
            Some(&mut enable as *mut u32 as *mut u8),
            Some(&mut size),
        );
        if got.is_err() || enable == 0 {
            let _ = RegCloseKey(key);
            return None;
        }

        // ProxyServer：可能是 "127.0.0.1:7890"，也可能是 "http=...;https=..."
        let mut buf = vec![0u8; 1024];
        let mut size = buf.len() as u32;
        let mut ty = REG_VALUE_TYPE::default();
        let name = HSTRING::from("ProxyServer");
        let got = RegQueryValueExW(
            key,
            &name,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(key);
        if got.is_err() {
            return None;
        }

        let wide: Vec<u16> = buf[..size as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let text = String::from_utf16_lossy(&wide);
        let text = text.trim_matches('\0').trim();
        if text.is_empty() {
            return None;
        }

        // 按协议分开写的时候优先 https，其次 http；单个地址就直接用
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
}

#[cfg(not(windows))]
fn system_proxy() -> Option<String> {
    None
}
