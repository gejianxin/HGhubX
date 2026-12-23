//! Cached proxy environment (`crate::env::proxy_env_snapshot`) & OS system proxy probes (`crate::net_pool::ProxySnapshot`).

/// 手动指定代理（排查 / 公司内网用）：`HGHUBX_PROXY=http://127.0.0.1:7897`。
pub(crate) fn proxy_override() -> Option<String> {
    crate::env::proxy_env_snapshot().proxy_override
}

/// 进程环境变量里有没有代理（reqwest 的 `system-proxy` 会自己读这些，不重复应用）。
pub(crate) fn env_proxy_set() -> bool {
    crate::env::proxy_env_snapshot().env_proxy_set
}

/// 应用层最终采用的显式代理（不含环境变量——那部分交给 reqwest）。
/// 优先级：`HGHUBX_PROXY` > 进程环境变量（reqwest 处理）> Windows SOCKS5 > Linux GNOME gsettings。
pub(super) fn system_explicit_proxy() -> Option<String> {
    if let Some(p) = proxy_override() {
        return Some(p);
    }
    if env_proxy_set() {
        return None;
    }
    windows_socks_proxy().or_else(gnome_proxy)
}

#[cfg(target_os = "windows")]
fn windows_socks_proxy() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    let enabled: u32 = key.get_value("ProxyEnable").ok()?;
    if enabled != 1 {
        return None;
    }
    let server: String = key.get_value("ProxyServer").ok()?;
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("socks5://") || trimmed.starts_with("socks5h://") {
        return Some(trimmed.to_string());
    }
    let mut has_http = false;
    let mut socks_val: Option<String> = None;
    for part in trimmed.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if matches!(k.as_str(), "http" | "https") && !v.is_empty() {
                has_http = true;
            } else if k == "socks" && !v.is_empty() {
                socks_val = Some(v.to_string());
            }
        }
    }
    if !has_http {
        if let Some(v) = socks_val {
            let host_port = v
                .strip_prefix("socks5://")
                .or_else(|| v.strip_prefix("socks5h://"))
                .unwrap_or(&v);
            return Some(format!("socks5h://{host_port}"));
        }
    }
    None
}

#[cfg(not(target_os = "windows"))]
fn windows_socks_proxy() -> Option<String> {
    None
}

pub(super) fn clear_proxy_env_cache() {
    crate::env::clear_proxy_env_snapshot();
    crate::net_pool::clear_proxy_caches();
}

/// Linux 桌面（GNOME）的固定手动代理（单飞 SWR 缓存实现见 `crate::net_pool`）。
pub(crate) fn gnome_proxy() -> Option<String> {
    crate::net_pool::gnome_proxy()
}

/// 操作系统级系统代理是否已启用（Windows 注册表 / macOS scutil / Linux GNOME），只报 bool。
pub(crate) fn system_proxy_enabled() -> bool {
    crate::net_pool::proxy_snapshot().is_os_proxy_enabled()
}

