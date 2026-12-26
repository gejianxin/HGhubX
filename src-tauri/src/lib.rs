mod api;
mod app_context;
mod apple_proxy;
mod authors;
mod cache;
mod categories;
mod danmaku;
mod download;
mod env;
mod i18n_err;
mod i18n_packs;
mod lines;
#[cfg(target_os = "linux")]
mod linux_window;
mod logging;
mod media;
mod media_cenc;
mod media_decrypt;
mod media_dns;
mod media_fetch;
mod media_prefetch;
mod media_range;
mod media_referer;
mod media_session;
mod media_stats;
mod media_unwrap;
mod net;
mod net_diag;
mod net_pool;
mod network_policy;
mod playback_log;
mod proxy;
mod remux;
mod session;
mod source;
mod updater;

pub(crate) fn runtime_handle() -> Option<tokio::runtime::Handle> {
    tokio::runtime::Handle::try_current().ok()
}

use api::Api;
use app_context::{default_data_dir, default_download_dir, init_tls, AppContext};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, Response, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_embed::Embed;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

const DEFAULT_PORT: u16 = 17650;

#[derive(Embed)]
#[folder = "../dist"]
struct FrontendAssets;

#[derive(Clone)]
struct ServerState {
    ctx: Arc<AppContext>,
    media_origin: String,
}

fn arg<T: DeserializeOwned>(body: &Value, camel: &str, snake: &str) -> Result<T, String> {
    let val = body
        .get(camel)
        .or_else(|| body.get(snake))
        .cloned()
        .ok_or_else(|| format!("缺少参数: {camel}"))?;
    serde_json::from_value(val).map_err(|e| format!("参数 {camel} 无效: {e}"))
}

fn opt_arg<T: DeserializeOwned>(body: &Value, camel: &str, snake: &str) -> Result<Option<T>, String> {
    match body.get(camel).or_else(|| body.get(snake)) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|e| format!("参数 {camel} 无效: {e}")),
    }
}

fn to_json<T: serde::Serialize>(res: Result<T, String>) -> Result<Value, String> {
    res.and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
}

async fn dispatch_command(ctx: Arc<AppContext>, cmd: &str, body: Value) -> Result<Value, String> {
    let api = ctx.api.as_ref();
    match cmd {
        "app_boot" => api::platform::app_boot(api).await,
        "system_bold_text"
        | "system_theme"
        | "sync_app_theme"
        | "set_system_bar_theme"
        | "sync_window_surface_icon"
        | "set_back_intercept"
        | "set_immersive"
        | "trigger_haptic"
        | "notify_app_foreground"
        | "sync_native_media_session"
        | "clear_native_media_session"
        | "tv_migration_complete" => Ok(Value::Null),
        "media_http_origin" => Err("纯 Rust HTTP 模式下媒体已同源代理".into()),
        "media_rx_bytes" => Ok(json!(media_stats::media_rx_bytes())),
        "playback_log_status" => to_json(playback_log::playback_log_status().await),
        "playback_log_set" => to_json(playback_log::playback_log_set(arg(&body, "enabled", "enabled")?).await),
        "playback_log_set_limit" => to_json(playback_log::playback_log_set_limit(arg(&body, "limitMb", "limit_mb")?).await),
        "playback_log_clear" => to_json(playback_log::playback_log_clear().await),
        "playback_log_write" => to_json(playback_log::playback_log_write(arg(&body, "entries", "entries")?).await),
        "playback_log_export_full" => to_json(
            playback_log::playback_log_export_full(
                &ctx,
                opt_arg(&body, "reveal", "reveal")?,
                opt_arg(&body, "title", "title")?,
            )
            .await,
        ),
        "playback_log_reveal_export" => to_json(
            playback_log::playback_log_reveal_export(
                &ctx,
                opt_arg(&body, "title", "title")?,
            )
            .await,
        ),
        "security_set" => to_json(api::platform::security_set(arg(&body, "strict", "strict")?).await),
        "debug_log" => to_json(api::platform::debug_log(&ctx, arg(&body, "msg", "msg")?).await),
        "net_diag" => api::platform::net_diag().await,
        "line_state" => api::lines::line_state().await,
        "line_set" => to_json(api::lines::line_set(api, arg(&body, "url", "url")?).await),
        "line_custom_set" => api::lines::line_custom_set(api, arg(&body, "url", "url")?).await,
        "line_reset" => api::lines::line_reset(api).await,
        "line_cancel" => to_json(api::lines::line_cancel().await),
        "line_mirrors" => api::lines::line_mirrors().await,
        "line_probe" => api::lines::line_probe(arg(&body, "urls", "urls")?).await,
        "line_auto" => api::lines::line_auto(api).await,
        "line_try_main" => api::lines::line_try_main(api).await,
        "line_health" => api::lines::line_health().await,
        "proxy_state" => api::lines::proxy_state().await,
        "proxy_set" => api::lines::proxy_set(arg(&body, "mode", "mode")?, arg(&body, "url", "url")?).await,
        "proxy_test" => api::lines::proxy_test(arg(&body, "mode", "mode")?, arg(&body, "url", "url")?).await,
        "check_update" => {
            api::update::check_update(
                opt_arg(&body, "edition", "edition")?,
                opt_arg(&body, "currentVersion", "current_version")?,
            )
            .await
        }
        "download_tv_update" => {
            api::update::download_tv_update(
                &ctx,
                arg(&body, "url", "url")?,
                opt_arg(&body, "size", "size")?,
                opt_arg(&body, "sha256", "sha256")?,
            )
            .await
        }
        "cancel_tv_update" => {
            api::update::cancel_tv_update();
            Ok(Value::Null)
        }
        "download_android_update" => {
            updater::download_android_update(arg(&body, "expectedTag", "expected_tag")?).await
        }
        "cancel_android_update" => {
            updater::cancel_android_update();
            Ok(Value::Null)
        }
        "desktop_update_capability" => Ok(updater::desktop_update_capability().await.unwrap_or(Value::Null)),
        "reserve_desktop_update" => updater::reserve_desktop_update(),
        "install_desktop_update" => {
            updater::install_desktop_update(
                arg(&body, "expectedTag", "expected_tag")?,
                arg(&body, "attemptId", "attempt_id")?,
            )
            .await
        }
        "cancel_desktop_update" => Ok(json!(updater::cancel_desktop_update(arg(&body, "attemptId", "attempt_id")?))),
        "open_url" => to_json(api::update::open_url(arg(&body, "url", "url")?).await),
        "set_orientation" => to_json(api::platform::set_orientation(arg(&body, "landscape", "landscape")?).await),
        "sync_ios_layout" => Ok(Value::Null),
        "set_text_interaction" => to_json(api::platform::set_text_interaction(arg(&body, "enabled", "enabled")?)),
        "api_login" => {
            api::account::api_login(
                api,
                arg(&body, "username", "username")?,
                arg(&body, "password", "password")?,
                opt_arg(&body, "expectedUserId", "expected_user_id")?,
                opt_arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "credentialOrigin", "credential_origin")?,
                opt_arg(&body, "sourceId", "source_id")?,
                opt_arg(&body, "fields", "fields")?.unwrap_or_default(),
                opt_arg(&body, "challenges", "challenges")?.unwrap_or_default(),
            )
            .await
        }
        "api_register" => {
            api::account::api_register(
                api,
                arg(&body, "username", "username")?,
                arg(&body, "password", "password")?,
                arg(&body, "email", "email")?,
                opt_arg(&body, "fields", "fields")?.unwrap_or_default(),
                opt_arg(&body, "challenges", "challenges")?.unwrap_or_default(),
            )
            .await
        }
        "api_logout" => {
            api::account::api_logout(
                &ctx,
                api,
                opt_arg(&body, "expectedUserId", "expected_user_id")?,
                opt_arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
            )
            .await
        }
        "api_me" => {
            api::account::api_me(
                api,
                opt_arg(&body, "expectedUserId", "expected_user_id")?,
                opt_arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
            )
            .await
        }
        "api_account_history" => {
            api::account::api_account_history(
                api,
                arg(&body, "expectedUserId", "expected_user_id")?,
                arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
            )
            .await
        }
        "api_account_history_record" => {
            api::account::api_account_history_record(
                api,
                arg(&body, "expectedUserId", "expected_user_id")?,
                arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
                arg(&body, "videoId", "video_id")?,
                arg(&body, "ep", "ep")?,
            )
            .await
        }
        "api_account_history_delete" => {
            api::account::api_account_history_delete(
                api,
                arg(&body, "expectedUserId", "expected_user_id")?,
                arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
                arg(&body, "ids", "ids")?,
            )
            .await
        }
        "api_feed" => api::feed::api_feed(api, arg(&body, "page", "page")?, arg(&body, "size", "size")?).await,
        "api_original_videos" => {
            api::feed::api_original_videos(
                api,
                arg(&body, "cate", "cate")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "sort", "sort")?,
                opt_arg(&body, "jsonOnly", "json_only")?,
            )
            .await
        }
        "api_topics" => api::feed::api_topics(api).await,
        "api_topic" => {
            api::feed::api_topic(
                api,
                arg(&body, "slug", "slug")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "sort", "sort")?,
            )
            .await
        }
        "api_tags" => api::feed::api_tags(api).await,
        "api_hot_tags" => api::feed::api_hot_tags(api).await,
        "api_tag_videos" => {
            api::feed::api_tag_videos(
                api,
                arg(&body, "tag", "tag")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "sort", "sort")?,
            )
            .await
        }
        "api_post_tag" => {
            api::feed::api_post_tag(
                api,
                arg(&body, "tag", "tag")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
            )
            .await
        }
        "api_category" => {
            api::feed::api_category(
                api,
                arg(&body, "cate", "cate")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "sort", "sort")?,
                opt_arg(&body, "jsonOnly", "json_only")?,
                opt_arg(&body, "order", "order")?,
            )
            .await
        }
        "api_rank" => api::feed::api_rank(api, arg(&body, "kind", "kind")?).await,
        "api_search" => {
            api::feed::api_search(
                api,
                arg(&body, "q", "q")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "kind", "kind")?,
            )
            .await
        }
        "api_search_hot" => api::feed::api_search_hot(api).await,
        "cache_stats" => to_json(api::platform::cache_stats(&ctx).await),
        "cache_clear" => to_json(api::platform::cache_clear(&ctx).await),
        "cache_set_limit" => to_json(
            api::platform::cache_set_limit(&ctx, arg(&body, "limitMb", "limit_mb")?).await,
        ),
        "api_posts" => {
            api::feed::api_posts(
                api,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "sort", "sort")?,
            )
            .await
        }
        "api_post" => api::feed::api_post(api, arg(&body, "id", "id")?).await,
        "api_post_playback" => api::feed::api_post_playback(api, arg(&body, "id", "id")?, opt_arg(&body, "interactive", "interactive")?).await,
        "api_post_like" => {
            api::interact::api_post_like(
                api,
                arg(&body, "id", "id")?,
                arg(&body, "on", "on")?,
                opt_arg(&body, "expectedUserId", "expected_user_id")?,
                opt_arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
            )
            .await
        }
        "api_post_collect" => {
            api::interact::api_post_collect(
                api,
                arg(&body, "id", "id")?,
                arg(&body, "on", "on")?,
                opt_arg(&body, "expectedUserId", "expected_user_id")?,
                opt_arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
            )
            .await
        }
        "api_post_comments" => {
            api::interact::api_post_comments(
                api,
                arg(&body, "id", "id")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
            )
            .await
        }
        "api_post_categories" => api::feed::api_post_categories(api).await,
        "api_post_category" => {
            api::feed::api_post_category(
                api,
                arg(&body, "route", "route")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "sort", "sort")?,
            )
            .await
        }
        "api_related" => api::feed::api_related(api, arg(&body, "id", "id")?).await,
        "api_following" => api::feed::api_following(api, arg(&body, "page", "page")?, arg(&body, "size", "size")?).await,
        "api_user" => api::feed::api_user(api, arg(&body, "id", "id")?).await,
        "api_user_stats" => api::feed::api_user_stats(api, arg(&body, "id", "id")?).await,
        "api_user_videos" => {
            api::feed::api_user_videos(
                api,
                arg(&body, "id", "id")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "sort", "sort")?,
            )
            .await
        }
        "api_popular_authors" => {
            authors::api_popular_authors(
                api,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
                opt_arg(&body, "sort", "sort")?,
            )
            .await
        }
        "api_categories" => categories::api_categories(api).await,
        "api_video" => api::video::api_video(api, arg(&body, "id", "id")?).await,
        "api_play" => api::video::api_play(api, arg(&body, "id", "id")?, arg(&body, "ep", "ep")?, opt_arg(&body, "interactive", "interactive")?).await,
        "hls_ad_filter_set" => to_json(api::platform::hls_ad_filter_set(arg(&body, "enabled", "enabled")?)),
        "api_comments" => {
            api::video::api_comments(
                api,
                arg(&body, "id", "id")?,
                arg(&body, "ep", "ep")?,
                arg(&body, "page", "page")?,
                arg(&body, "size", "size")?,
            )
            .await
        }
        "api_comment_send" => {
            api::video::api_comment_send(
                api,
                arg(&body, "id", "id")?,
                arg(&body, "ep", "ep")?,
                arg(&body, "text", "text")?,
                opt_arg(&body, "replyId", "reply_id")?,
            )
            .await
        }
        "api_like" => {
            api::interact::api_like(
                api,
                arg(&body, "id", "id")?,
                arg(&body, "ep", "ep")?,
                arg(&body, "on", "on")?,
                opt_arg(&body, "expectedUserId", "expected_user_id")?,
                opt_arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
            )
            .await
        }
        "api_collect" => {
            api::interact::api_collect(
                api,
                arg(&body, "id", "id")?,
                arg(&body, "on", "on")?,
                opt_arg(&body, "expectedUserId", "expected_user_id")?,
                opt_arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
            )
            .await
        }
        "api_follow" => {
            api::interact::api_follow(
                api,
                arg(&body, "uid", "uid")?,
                arg(&body, "on", "on")?,
                opt_arg(&body, "expectedUserId", "expected_user_id")?,
                opt_arg(&body, "expectedOrigin", "expected_origin")?,
                opt_arg(&body, "expectedSourceId", "expected_source_id")?,
            )
            .await
        }
        "source_state" => to_json(source::commands::source_state().await),
        "source_import" => to_json(
            source::commands::source_import(
                arg(&body, "input", "input")?,
                opt_arg(&body, "activate", "activate")?,
            )
            .await,
        ),
        "source_resolve_import" => to_json(
            source::commands::source_resolve_import(
                &ctx,
                arg(&body, "input", "input")?,
                opt_arg(&body, "activate", "activate")?,
            )
            .await,
        ),
        "source_resolve_file_import" => to_json(
            source::commands::source_resolve_file_import(
                &ctx,
                arg(&body, "id", "id")?,
                opt_arg(&body, "activate", "activate")?,
            )
            .await,
        ),
        "source_import_subscription" => to_json(
            source::commands::source_import_subscription(
                &ctx,
                arg(&body, "items", "items")?,
                opt_arg(&body, "activateFirst", "activate_first")?,
            )
            .await,
        ),
        "source_probe_subscription" => to_json(
            source::commands::source_probe_subscription(arg(&body, "items", "items")?).await,
        ),
        "source_activate" => to_json(
            source::commands::source_activate(&ctx, opt_arg(&body, "id", "id")?).await,
        ),
        "source_rollback" => to_json(
            source::commands::source_rollback(arg(&body, "id", "id")?).await,
        ),
        "source_remove" => to_json(
            source::commands::source_remove(&ctx, arg(&body, "id", "id")?).await,
        ),
        "source_remove_many" => to_json(
            source::commands::source_remove_many(&ctx, arg(&body, "ids", "ids")?).await,
        ),
        "source_set_allow_untrusted" => to_json(
            source::commands::source_set_allow_untrusted(arg(&body, "allow", "allow")?).await,
        ),
        "source_create_share_link" => to_json(
            source::commands::source_create_share_link(&ctx, arg(&body, "ids", "ids")?).await,
        ),
        "source_check_update" => to_json(
            source::commands::source_check_update(arg(&body, "id", "id")?).await,
        ),
        "source_test" => to_json(
            source::commands::source_test(
                arg(&body, "id", "id")?,
                opt_arg(&body, "query", "query")?,
            )
            .await,
        ),
        "api_auth_send_code" => {
            source::auth::api_auth_send_code(
                arg(&body, "mode", "mode")?,
                arg(&body, "field", "field")?,
                arg(&body, "target", "target")?,
                opt_arg(&body, "purpose", "purpose")?,
                opt_arg(&body, "fields", "fields")?,
                opt_arg(&body, "challenges", "challenges")?,
            )
            .await
        }
        "api_auth_captcha" => {
            source::auth::api_auth_captcha(
                arg(&body, "mode", "mode")?,
                arg(&body, "field", "field")?,
                opt_arg(&body, "purpose", "purpose")?,
            )
            .await
        }
        "source_cookie_status" => to_json(
            source::commands::source_cookie_status(arg(&body, "id", "id")?).await,
        ),
        "source_cookie_list_all" => to_json(source::commands::source_cookie_list_all().await),
        "source_import_cookies" => to_json(
            source::commands::source_import_cookies(
                (*ctx).clone(),
                arg(&body, "id", "id")?,
                arg(&body, "raw", "raw")?,
            )
            .await,
        ),
        "source_clear_cookies" => to_json(
            source::commands::source_clear_cookies(
                (*ctx).clone(),
                arg(&body, "id", "id")?,
                opt_arg(&body, "origin", "origin")?,
            )
            .await,
        ),
        "source_clear_all_cookies" => to_json(
            source::commands::source_clear_all_cookies((*ctx).clone()).await,
        ),
        "source_verify_site" => to_json(
            source::commands::source_verify_site(
                (*ctx).clone(),
                arg(&body, "id", "id")?,
            )
            .await,
        ),
        "source_video_detail" => {
            source::commands::source_video_detail(
                &api.session,
                arg(&body, "sourceId", "source_id")?,
                arg(&body, "id", "id")?,
            )
            .await
        }
        "source_post_detail" => {
            source::commands::source_post_detail(
                &api.session,
                arg(&body, "sourceId", "source_id")?,
                arg(&body, "id", "id")?,
            )
            .await
        }
        "browser_verify_confirm" => to_json(source::commands::browser_verify_confirm()),
        "browser_verify_reload" => to_json(source::commands::browser_verify_reload()),
        "browser_verify_bounds" => to_json(source::commands::browser_verify_bounds(
            arg(&body, "x", "x")?,
            arg(&body, "y", "y")?,
            arg(&body, "width", "width")?,
            arg(&body, "height", "height")?,
        )),
        "browser_verify_focus" | "browser_verify_cancel" | "source_browser_fetch_complete" => {
            Ok(Value::Null)
        }
        "lan_set_platform_interfaces" => to_json(source::lan::lan_set_platform_interfaces(
            arg(&body, "interfaces", "interfaces")?,
        )),
        "source_take_deep_link" => Ok(json!(source::commands::source_take_deep_link())),
        "source_peek_file_import" => Ok(json!(source::file_import::source_peek_file_import().await)),
        "source_ack_file_import" => Ok(json!(source::file_import::source_ack_file_import(arg(&body, "id", "id")?).await)),
        "source_open_browser" => to_json(
            source::browser::source_open_browser(
                &ctx,
                opt_arg(&body, "id", "id")?,
                opt_arg(&body, "path", "path")?,
            )
            .await,
        ),
        "i18n_fetch_registry" => to_json(
            i18n_packs::commands::i18n_fetch_registry(
                &ctx,
                opt_arg(&body, "forceRefresh", "force_refresh")?,
            )
            .await,
        ),
        "i18n_download_pack" => to_json(
            i18n_packs::commands::i18n_download_pack(
                &ctx,
                arg(&body, "locale", "locale")?,
            )
            .await,
        ),
        "i18n_list_installed" => to_json(i18n_packs::commands::i18n_list_installed(&ctx).await),
        "i18n_read_pack" => to_json(
            i18n_packs::commands::i18n_read_pack(
                &ctx,
                arg(&body, "locale", "locale")?,
            )
            .await,
        ),
        "i18n_remove_pack" => to_json(
            i18n_packs::commands::i18n_remove_pack(
                &ctx,
                arg(&body, "locale", "locale")?,
            )
            .await,
        ),
        "source_lan_push_start" => to_json(source::lan::legacy::source_lan_push_start((*ctx).clone()).await),
        "source_lan_push_stop" => to_json(source::lan::legacy::source_lan_push_stop()),
        "source_lan_push_status" => to_json(source::lan::legacy::source_lan_push_status()),
        "source_lan_push_to_tv" => to_json(
            source::lan::legacy::source_lan_push_to_tv(
                arg(&body, "targetUrl", "target_url")?,
                arg(&body, "sourceId", "source_id")?,
                opt_arg(&body, "pin", "pin")?,
            )
            .await,
        ),
        "tv_peer_start" => to_json(
            source::lan::legacy::tv_peer_start((*ctx).clone(), opt_arg(&body, "deviceName", "device_name")?)
                .await,
        ),
        "tv_peer_update_snapshot" => to_json(
            source::lan::legacy::tv_peer_update_snapshot(arg(&body, "snapshot", "snapshot")?).await,
        ),
        "tv_peer_discover" => to_json(source::lan::legacy::tv_peer_discover().await),
        "tv_peer_list" => Ok(json!(source::lan::legacy::tv_peer_list())),
        "tv_peer_remove" => to_json(source::lan::legacy::tv_peer_remove(arg(&body, "pairId", "pair_id")?).await),
        "lan_get_config" => to_json(source::lan::lan_get_config()),
        "lan_list_peers" => to_json(source::lan::lan_list_peers()),
        "lan_unpair_peer" => to_json(source::lan::lan_unpair_peer(arg(&body, "pairId", "pair_id")?).await),
        "lan_discover_refresh" => to_json(source::lan::lan_discover_refresh((*ctx).clone()).await),
        "lan_update_local_snapshot" => to_json(source::lan::lan_update_local_snapshot(arg(&body, "snapshot", "snapshot")?).await),
        "lan_session_start" => to_json(
            source::lan::lan_session_start(
                (*ctx).clone(),
                opt_arg(&body, "deviceName", "device_name")?,
                opt_arg::<String>(&body, "deviceKind", "device_kind")?.unwrap_or_else(|| "desktop".into()),
                opt_arg::<String>(&body, "edition", "edition")?.unwrap_or_else(|| "standard".into()),
                opt_arg::<String>(&body, "appVersion", "app_version")?.unwrap_or_else(|| env!("CARGO_PKG_VERSION").into()),
                opt_arg::<bool>(&body, "discoverable", "discoverable")?.unwrap_or(true),
                opt_arg(&body, "allowBackground", "allow_background")?,
            )
            .await,
        ),
        "lan_session_stop" => to_json(
            source::lan::lan_session_stop(
                (*ctx).clone(),
                opt_arg(&body, "keepBackground", "keep_background")?,
            )
            .await,
        ),
        "lan_session_update_config" => to_json(
            source::lan::lan_session_update_config(
                opt_arg(&body, "deviceName", "device_name")?,
                opt_arg(&body, "allowBackground", "allow_background")?,
            )
            .await,
        ),
        "lan_connect" => to_json(
            source::lan::lan_connect(
                (*ctx).clone(),
                arg(&body, "ip", "ip")?,
                arg(&body, "port", "port")?,
                opt_arg(&body, "deviceId", "device_id")?,
                opt_arg(&body, "pairId", "pair_id")?,
                opt_arg(&body, "code", "code")?,
                opt_arg(&body, "token", "token")?,
                opt_arg::<bool>(&body, "wantRemember", "want_remember")?.unwrap_or(false),
            )
            .await,
        ),
        "lan_connect_cancel" => to_json(source::lan::lan_connect_cancel(arg(&body, "reqId", "req_id")?)),
        "lan_respond_request" => to_json(
            source::lan::lan_respond_request(
                (*ctx).clone(),
                arg(&body, "reqId", "req_id")?,
                arg(&body, "accept", "accept")?,
                opt_arg::<bool>(&body, "remember", "remember")?.unwrap_or(false),
            )
            .await,
        ),
        "lan_disconnect" => to_json(source::lan::lan_disconnect(arg(&body, "sessionId", "session_id")?).await),
        "lan_fetch_peer_catalog" => to_json(source::lan::lan_fetch_peer_catalog(arg(&body, "sessionId", "session_id")?).await),
        "lan_push_sources" => to_json(
            source::lan::lan_push_sources(
                (*ctx).clone(),
                arg(&body, "sessionId", "session_id")?,
                arg(&body, "sourceIds", "source_ids")?,
                opt_arg(&body, "overwriteConflicts", "overwrite_conflicts")?,
                opt_arg(&body, "activateFirstIfNone", "activate_first_if_none")?,
                opt_arg(&body, "includeCookies", "include_cookies")?,
            )
            .await,
        ),
        "lan_push_source_cookies" => to_json(
            source::lan::lan_push_source_cookies(
                ctx.as_ref(),
                arg(&body, "sessionId", "session_id")?,
                arg(&body, "sourceId", "source_id")?,
            )
            .await,
        ),
        "danmaku_test_server" => to_json(
            danmaku::danmaku_test_server(
                arg(&body, "serverUrl", "server_url")?,
                opt_arg(&body, "token", "token")?,
                opt_arg(&body, "allowLocalHttp", "allow_local_http")?,
            )
            .await,
        ),
        "danmaku_search" => to_json(
            danmaku::danmaku_search(
                arg(&body, "serverUrl", "server_url")?,
                opt_arg(&body, "token", "token")?,
                opt_arg(&body, "allowLocalHttp", "allow_local_http")?,
                arg(&body, "keyword", "keyword")?,
            )
            .await,
        ),
        "danmaku_bangumi" => to_json(
            danmaku::danmaku_bangumi(
                arg(&body, "serverUrl", "server_url")?,
                opt_arg(&body, "token", "token")?,
                opt_arg(&body, "allowLocalHttp", "allow_local_http")?,
                arg(&body, "animeId", "anime_id")?,
            )
            .await,
        ),
        "danmaku_match" => to_json(
            danmaku::danmaku_match(
                arg(&body, "serverUrl", "server_url")?,
                opt_arg(&body, "token", "token")?,
                opt_arg(&body, "allowLocalHttp", "allow_local_http")?,
                arg(&body, "title", "title")?,
                opt_arg(&body, "episode", "episode")?,
                opt_arg(&body, "episodeTitle", "episode_title")?,
                opt_arg(&body, "totalEpisodes", "total_episodes")?,
            )
            .await,
        ),
        "danmaku_fetch_comments" => to_json(
            danmaku::danmaku_fetch_comments(
                arg(&body, "serverUrl", "server_url")?,
                opt_arg(&body, "token", "token")?,
                opt_arg(&body, "allowLocalHttp", "allow_local_http")?,
                arg(&body, "episodeId", "episode_id")?,
                opt_arg(&body, "chConvert", "ch_convert")?,
            )
            .await,
        ),
        "danmaku_fetch_url" => to_json(
            danmaku::danmaku_fetch_url(
                arg(&body, "url", "url")?,
                opt_arg(&body, "headers", "headers")?,
                opt_arg(&body, "allowLocalHttp", "allow_local_http")?,
            )
            .await,
        ),
        "danmaku_source_fetch" => to_json(
            danmaku::danmaku_source_fetch(
                arg(&body, "id", "id")?,
                arg(&body, "ep", "ep")?,
            )
            .await,
        ),
        "source_preview_import" => to_json(
            source::commands::source_preview_import(
                ctx.as_ref(),
                arg(&body, "input", "input")?,
            )
            .await,
        ),
        "source_commit_preview" => to_json(
            source::commands::source_commit_preview(
                ctx.as_ref(),
                arg(&body, "previewId", "preview_id")?,
                opt_arg(&body, "selectedIds", "selected_ids")?,
                opt_arg(&body, "activate", "activate")?,
            )
            .await,
        ),
        "source_discard_preview" => {
            source::commands::source_discard_preview(arg(&body, "previewId", "preview_id")?);
            Ok(Value::Null)
        }
        "lan_pull_sources" => to_json(
            source::lan::lan_pull_sources(
                (*ctx).clone(),
                arg(&body, "sessionId", "session_id")?,
                arg(&body, "sourceIds", "source_ids")?,
                opt_arg(&body, "overwriteConflicts", "overwrite_conflicts")?,
            )
            .await,
        ),
        "lan_sync_state" => to_json(
            source::lan::lan_sync_state(
                (*ctx).clone(),
                arg(&body, "sessionId", "session_id")?,
                arg(&body, "payload", "payload")?,
            )
            .await,
        ),
        "lan_send_handoff" => to_json(
            source::lan::lan_send_handoff(
                (*ctx).clone(),
                opt_arg(&body, "sessionId", "session_id")?,
                opt_arg(&body, "pairId", "pair_id")?,
                opt_arg(&body, "ip", "ip")?,
                opt_arg(&body, "port", "port")?,
                arg(&body, "payload", "payload")?,
            )
            .await,
        ),
        "tv_peer_pair_qr" => to_json(
            source::lan::legacy::tv_peer_pair_qr(
                arg(&body, "targetUrl", "target_url")?,
                arg(&body, "phoneName", "phone_name")?,
                arg(&body, "includeSource", "include_source")?,
                opt_arg(&body, "sync", "sync")?,
            )
            .await,
        ),
        "tv_peer_pair_code" => to_json(
            source::lan::legacy::tv_peer_pair_code(
                arg(&body, "ip", "ip")?,
                arg(&body, "port", "port")?,
                arg(&body, "code", "code")?,
                arg(&body, "phoneName", "phone_name")?,
                arg(&body, "includeSource", "include_source")?,
                opt_arg(&body, "sync", "sync")?,
            )
            .await,
        ),
        "tv_peer_sync" => to_json(
            source::lan::legacy::tv_peer_sync(
                arg(&body, "pairId", "pair_id")?,
                opt_arg(&body, "ipOverride", "ip_override")?,
                opt_arg(&body, "portOverride", "port_override")?,
                arg(&body, "includeSource", "include_source")?,
                opt_arg(&body, "sync", "sync")?,
            )
            .await,
        ),
        "download_start" => to_json(
            download::download_start(
                ctx,
                arg(&body, "url", "url")?,
                arg(&body, "title", "title")?,
                opt_arg(&body, "subtitle", "subtitle")?,
            )
            .await,
        ),
        "download_series" => to_json(
            download::download_series(
                ctx,
                arg(&body, "videoId", "video_id")?,
                arg(&body, "title", "title")?,
                arg(&body, "episodes", "episodes")?,
                opt_arg(&body, "preferHevc", "prefer_hevc")?,
            )
            .await,
        ),
        "download_cancel" => to_json(download::download_cancel(&ctx, arg(&body, "id", "id")?).await),
        "download_cancel_all" => to_json(download::download_cancel_all(&ctx).await),
        "download_list" => to_json(download::download_list().await),
        "download_remove" => to_json(download::download_remove(arg(&body, "id", "id")?).await),
        "download_dir" => to_json(download::download_dir(&ctx).await),
        "download_set_dir" => to_json(download::download_set_dir(&ctx, opt_arg(&body, "dir", "dir")?).await),
        "download_format" => to_json(download::download_get_format().await),
        "download_set_format" => to_json(download::download_set_format(arg(&body, "format", "format")?).await),
        "download_convert" => to_json(
            download::download_convert(
                &ctx,
                arg(&body, "id", "id")?,
                arg(&body, "format", "format")?,
            )
            .await,
        ),
        "download_scan_local_videos" => to_json(
            download::download_scan_local_videos(&ctx, opt_arg(&body, "dir", "dir")?).await,
        ),
        "download_batch_convert" => to_json(
            download::download_batch_convert(
                &ctx,
                arg(&body, "paths", "paths")?,
                arg(&body, "format", "format")?,
                opt_arg(&body, "deleteSource", "delete_source")?,
            )
            .await,
        ),
        "download_open_dir" => to_json(download::download_open_dir(&ctx).await),
        "download_pick_dir" => to_json(
            download::download_pick_dir(&ctx, opt_arg(&body, "initialDir", "initial_dir")?).await,
        ),
        "app_exit" => {
            tokio::spawn(async {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                std::process::exit(0);
            });
            Ok(Value::Null)
        }
        _ => Err(format!("未知命令: {cmd}")),
    }
}

async fn handle_invoke(
    State(state): State<ServerState>,
    Path(cmd): Path<String>,
    body: Option<Json<Value>>,
) -> (StatusCode, Json<Value>) {
    let payload = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    match dispatch_command(state.ctx.clone(), &cmd, payload).await {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
    }
}

async fn handle_events(
    State(state): State<ServerState>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let rx = state.ctx.events.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(ev) => {
            let data = serde_json::to_string(&ev.payload).unwrap_or_else(|_| "null".into());
            Some(Ok(Event::default().event(ev.event).data(data)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn handle_media(
    State(state): State<ServerState>,
    Path(subpath): Path<String>,
    method: Method,
    headers: HeaderMap,
    Query(query_map): Query<HashMap<String, String>>,
) -> Response<Body> {
    let path = format!("/{subpath}");
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(query_map.iter())
        .finish();
    let range = if method == Method::GET
        && !headers.contains_key("If-Range")
        && headers.get_all("Range").iter().count() == 1
    {
        headers.get("Range").and_then(|v| v.to_str().ok()).map(str::to_owned)
    } else {
        None
    };

    let media_resp = media::handle(&path, &query, &state.media_origin, range.as_deref()).await;
    let (parts, bytes) = media_resp.into_parts();
    let mut builder = Response::builder().status(parts.status);
    for (k, v) in parts.headers.iter() {
        builder = builder.header(k, v);
    }
    builder
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::empty()).unwrap())
}

fn serve_asset(path: &str) -> Response<Body> {
    let trimmed = path.trim_start_matches('/');
    let key = if trimmed.is_empty() { "index.html" } else { trimmed };
    let asset = FrontendAssets::get(key).or_else(|| FrontendAssets::get("index.html"));
    let Some(file) = asset else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("Frontend assets not embedded. Run `pnpm build` first."))
            .unwrap();
    };
    let mime = mime_guess::from_path(if FrontendAssets::get(key).is_some() { key } else { "index.html" })
        .first_or_octet_stream();
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_str(mime.as_ref()).unwrap_or(HeaderValue::from_static("application/octet-stream")),
        );
    if key.starts_with("assets/") {
        builder = builder.header(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    builder.body(Body::from(file.data.into_owned())).unwrap()
}

async fn handle_index() -> Response<Body> {
    serve_asset("index.html")
}

async fn handle_static(Path(path): Path<String>) -> Response<Body> {
    serve_asset(&path)
}

fn parse_cli() -> (Option<u16>, bool, bool) {
    let mut port: Option<u16> = std::env::var("HGHUBX_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok());
    let mut no_open = std::env::var("HGHUBX_NO_OPEN")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let mut use_browser = std::env::var("HGHUBX_BROWSER")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--no-open" {
            no_open = true;
        } else if arg == "--browser" {
            use_browser = true;
        } else if arg == "--port" {
            if let Some(p) = args.next().and_then(|v| v.parse::<u16>().ok()) {
                port = Some(p);
            }
        } else if let Some(rest) = arg.strip_prefix("--port=") {
            if let Ok(p) = rest.parse::<u16>() {
                port = Some(p);
            }
        }
    }
    (port, no_open, use_browser)
}

pub fn run() {
    init_tls();
    let (requested_port, no_open, use_browser) = parse_cli();

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if !no_open && !use_browser {
        let (tx, rx) = std::sync::mpsc::channel::<(String, std::path::PathBuf)>();
        std::thread::spawn(move || {
            run_server(requested_port, Some(tx));
        });
        let (base_url, data_dir) = rx.recv().expect("HTTP server failed to start");

        #[cfg(target_os = "windows")]
        {
            let _ = data_dir;
            run_desktop_window(&base_url);
            return;
        }

        #[cfg(target_os = "linux")]
        {
            if let Err(err) = linux_window::run_desktop_window(&base_url, &data_dir) {
                eprintln!("HGhubX 独立窗口启动失败: {err}");
                eprintln!("提示: 请确认系统已安装 libgtk-3-0 与 libwebkit2gtk-4.1-0（或 libwebkit2gtk-4.0-37）；如需无头模式可加 --no-open。");
                std::process::exit(1);
            }
            return;
        }
    }

    let base_url = run_server_blocking(requested_port, !no_open && use_browser);
    let _ = base_url;
}

fn run_server_blocking(requested_port: Option<u16>, auto_open_browser: bool) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

    rt.block_on(async move {
        let (listener, app, base_url, _data_dir) = prepare_server(requested_port).await;
        println!("HGhubX v{} running at {base_url}", env!("CARGO_PKG_VERSION"));
        if auto_open_browser {
            let _ = open::that_detached(&base_url);
        }
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await
            .expect("HTTP server error");
    });
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn run_server(
    requested_port: Option<u16>,
    ready_tx: Option<std::sync::mpsc::Sender<(String, std::path::PathBuf)>>,
) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

    rt.block_on(async move {
        let (listener, app, base_url, data_dir) = prepare_server(requested_port).await;
        if let Some(tx) = ready_tx {
            let _ = tx.send((base_url, data_dir));
        }
        axum::serve(listener, app)
            .await
            .expect("HTTP server error");
    });
}

async fn prepare_server(
    requested_port: Option<u16>,
) -> (tokio::net::TcpListener, Router, String, std::path::PathBuf) {
    let data_dir = default_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    net::bind_base(&data_dir);
    cache::bind(&data_dir);
    playback_log::bind(&data_dir);
    download::bind(&data_dir);
    i18n_packs::bind(&data_dir);
    source::bind(&data_dir);

    let api = Arc::new(Api::new());
    api.session.bind(data_dir.clone());
    let download_dir = default_download_dir(&data_dir);
    let ctx = Arc::new(AppContext::new(api, data_dir.clone(), download_dir));

    let listener = match requested_port {
        Some(p) => tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], p)))
            .await
            .unwrap_or_else(|e| panic!("无法监听 127.0.0.1:{p}: {e}")),
        None => match tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT))).await {
            Ok(l) => l,
            Err(_) => tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("无法绑定本地回环端口"),
        },
    };
    let addr = listener.local_addr().expect("无法获取监听地址");
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let state = ServerState {
        ctx,
        media_origin: format!("{base_url}/hg"),
    };

    let app = Router::new()
        .route("/api/invoke/{cmd}", post(handle_invoke))
        .route("/api/events", get(handle_events))
        .route("/hg/{*subpath}", get(handle_media))
        .route("/", get(handle_index))
        .route("/{*path}", get(handle_static))
        .with_state(state);

    (listener, app, base_url, data_dir)
}

#[cfg(target_os = "windows")]
fn run_desktop_window(base_url: &str) {
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use wry::WebViewBuilder;

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("HGhubX")
        .with_inner_size(LogicalSize::new(1200.0, 820.0))
        .with_min_inner_size(LogicalSize::new(380.0, 600.0))
        .build(&event_loop)
        .expect("创建桌面窗口失败");

    let _webview = WebViewBuilder::new()
        .with_url(base_url)
        .build(&window)
        .expect("初始化 WebView2 失败");

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
}
