//! Pure-Rust stub for isolated WebView browser-mode fetching.

use crate::app_context::AppContext;

pub(crate) fn set_app_theme_dark(_dark: bool) {}
pub(crate) fn set_app_verify_title(_title: Option<String>) {}
pub(crate) fn clear_for_source(_app: Option<&AppContext>, _source_id: &str) {}
pub(crate) fn clear_all(_app: Option<&AppContext>) {}
