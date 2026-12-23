//! Process commands: logging, diagnostics, orientation, boot, security, cache.

use super::Api;
use crate::app_context::AppContext;
use crate::net::base;
use serde_json::{json, Value};

pub async fn debug_log(app: &AppContext, msg: String) -> Result<(), String> {
    crate::logging::append_debug(&app.data_dir, &msg)
}

pub async fn net_diag() -> Result<Value, String> {
    Ok(crate::net::diagnose().await)
}

pub async fn set_orientation(_landscape: bool) -> Result<(), String> {
    Ok(())
}

pub fn set_text_interaction(_enabled: bool) -> Result<(), String> {
    Ok(())
}

pub async fn app_boot(state: &Api) -> Result<Value, String> {
    let origin = base();
    let source_id = crate::source::active_source_id();
    let account_supported = crate::source::active_supports_account();
    if account_supported && crate::network_policy::strict_security() {
        state.session.reconcile_on_boot(&source_id, &origin).await;
    }
    let origin = base();
    let credentials_allowed = account_supported
        && crate::session::boot_credentials_visible(
            crate::network_policy::strict_security(),
            crate::net::trusted_auth_origin(&origin),
            state.session.token(&source_id, &origin).is_some(),
        );
    Ok(json!({
        "user": if credentials_allowed { state.session.user(&source_id, &origin) } else { Value::Null },
        "logged_in": credentials_allowed && state.session.token(&source_id, &origin).is_some(),
        "base": origin,
        "strict_security": crate::network_policy::strict_security(),
        "cli_relaxed": crate::network_policy::cli_strict_override() == Some(false),
    }))
}

pub async fn security_set(strict: bool) -> Result<bool, String> {
    crate::network_policy::set_strict_security(strict)?;
    crate::net::refresh_client();
    crate::playback_log::record(
        "security.mode_changed",
        json!({"strict": crate::network_policy::strict_security()}),
    );
    Ok(crate::network_policy::strict_security())
}

/// 切换 VOD HLS 插播广告短块过滤。设置由前端持久化，本命令同步媒体层状态并
/// 递增 PL_CACHE 代次，使切换前的改写缓存立即失效。
pub fn hls_ad_filter_set(enabled: bool) -> Result<bool, String> {
    crate::media_range::set_hls_ad_filter_enabled(enabled);
    Ok(crate::media_range::hls_ad_filter_enabled())
}

/* ───────────────────────── 本地缓存 ───────────────────────── */

pub async fn cache_stats(app: &AppContext) -> Result<crate::cache::CacheStatsReport, String> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || crate::cache::cache_stats(&app))
        .await
        .map_err(|e| e.to_string())
}

pub async fn cache_clear(app: &AppContext) -> Result<crate::cache::CacheClearReport, String> {
    crate::cache::clear_all(app).await
}

pub async fn cache_set_limit(
    app: &AppContext,
    limit_mb: u64,
) -> Result<crate::cache::CacheStatsReport, String> {
    crate::cache::set_limit_mb(app, limit_mb)
}
