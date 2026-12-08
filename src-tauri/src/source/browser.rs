//! Pure-Rust stub for browser-mode source viewer (Tauri WebView window is not used).

use crate::app_context::AppContext;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserLaunch {
    pub url: String,
    pub label: String,
}

pub(crate) fn close_for_removed_or_switched(_app: &AppContext, _keep_source_id: Option<&str>) {}

pub async fn source_open_browser(
    _app: &AppContext,
    _id: Option<String>,
    _path: Option<String>,
) -> Result<SourceBrowserLaunch, String> {
    Err("当前纯 Rust 桌面版暂不支持内嵌浏览器模式".into())
}
