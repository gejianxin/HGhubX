//! Five Tauri IPC commands for official downloadable i18n packs.
//! No arbitrary URL or local-file import command is exposed.

use super::{net, store, InstalledPackSummary, LoadedPack, RegistrySnapshot};
use crate::app_context::AppContext;

pub async fn i18n_fetch_registry(
    app: &AppContext,
    force_refresh: Option<bool>,
) -> Result<RegistrySnapshot, String> {
    let root = store::resolve_root(app)?;
    net::fetch_registry(&root, force_refresh.unwrap_or(false)).await
}

pub async fn i18n_download_pack(
    app: &AppContext,
    locale: String,
) -> Result<InstalledPackSummary, String> {
    let root = store::resolve_root(app)?;
    net::download_and_install_pack(app, &root, &locale).await
}

pub async fn i18n_list_installed(
    app: &AppContext,
) -> Result<Vec<InstalledPackSummary>, String> {
    let root = store::resolve_root(app)?;
    tokio::task::spawn_blocking(move || store::list_installed(&root))
        .await
        .map_err(|_| "读取已安装语言包失败".to_string())?
}

pub async fn i18n_read_pack(
    app: &AppContext,
    locale: String,
) -> Result<LoadedPack, String> {
    let root = store::resolve_root(app)?;
    tokio::task::spawn_blocking(move || store::read_pack(&root, &locale))
        .await
        .map_err(|_| "读取语言包失败".to_string())?
}

pub async fn i18n_remove_pack(
    app: &AppContext,
    locale: String,
) -> Result<Vec<InstalledPackSummary>, String> {
    let root = store::resolve_root(app)?;
    tokio::task::spawn_blocking(move || store::remove_pack(&root, &locale))
        .await
        .map_err(|_| "卸载语言包失败".to_string())?
}
