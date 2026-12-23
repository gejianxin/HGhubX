//! Pure-Rust stub for isolated WebView browser-mode fetching.

use crate::app_context::AppContext;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::Notify;

#[derive(Clone, Debug, Default)]
pub(crate) struct BrowserFetchRequest {
    pub trace: Option<String>,
    pub source_id: String,
    pub source_name: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub request_cookies: BTreeMap<String, String>,
    pub seed_cookies: BTreeMap<String, String>,
    pub allowed_origins: Vec<String>,
    pub navigation_origins: Vec<String>,
    pub cookie_origins: Vec<String>,
    pub timeout_ms: u64,
    pub wait_for_selector: Option<String>,
    pub browser_ready_html: Vec<String>,
    pub wait_ms: u64,
    pub render: bool,
    pub allow_interactive: bool,
    pub interactive_budget: Option<u64>,
    pub manual_capture: bool,
    pub allow_any_https_nav: bool,
    pub cancel_flag: Arc<AtomicBool>,
    pub cancel_notify: Arc<Notify>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct BrowserFetchResponse {
    pub status: u16,
    pub url: String,
    pub body: String,
    pub headers: HashMap<String, String>,
    pub cookies: BTreeMap<String, String>,
    pub cookies_by_origin: BTreeMap<String, BTreeMap<String, String>>,
    pub user_agent: Option<String>,
}

pub(crate) fn set_app_theme_dark(_dark: bool) {}
pub(crate) fn set_app_verify_title(_title: Option<String>) {}
pub(crate) fn clear_for_source(_app: Option<&AppContext>, _source_id: &str) {}
pub(crate) fn clear_if_touched(_app: Option<&AppContext>, _source_id: &str) {}
pub(crate) fn clear_all(_app: Option<&AppContext>) {}
pub(crate) fn confirm_active_capture() -> bool {
    false
}
pub(crate) fn reload_active_capture() -> bool {
    false
}
pub(crate) fn set_embedded_bounds(_x: f64, _y: f64, _width: f64, _height: f64) {}
pub(crate) fn origin_allowed(_url: &url::Url, _allowed_origins: &[String]) -> bool {
    false
}
pub(crate) async fn execute(_req: BrowserFetchRequest) -> Result<BrowserFetchResponse, String> {
    Err("纯 Rust 桌面版暂不支持内嵌浏览器采集".into())
}
