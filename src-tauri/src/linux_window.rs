#![cfg(target_os = "linux")]

//! Linux 独立桌面窗口：
//! 1. 优先检测系统已安装的 Chromium 系列浏览器（如 Chrome / Chromium / Edge / Deepin Browser），
//!    以 `--app=<url>` + 独立 `--user-data-dir` 启动无地址栏/无标签栏的独立应用窗口，
//!    使用完整的 Chromium 媒体解码管线（避免旧版系统 GStreamer `qtdemux` 导致 `MEDIA_DECODE`），
//!    并关闭窗口后随进程一并退出；
//! 2. 若未检测到 Chromium 浏览器或设置 `HGHUBX_WEBVIEW=webkit`，回退到运行期 `dlopen` 动态加载
//!    系统 GTK3 + WebKit2GTK，保持零 C/C++ 编译期依赖与零 `-dev` 头文件要求。

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_ulong, c_void};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

const APP_ICON_PNG: &[u8] = include_bytes!("../icons/128x128.png");

type GSetStrFn = unsafe extern "C" fn(*const c_char);
type GtkInitCheckFn = unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) -> c_int;
type GtkWindowNewFn = unsafe extern "C" fn(c_int) -> *mut c_void;
type GtkWindowSetTitleFn = unsafe extern "C" fn(*mut c_void, *const c_char);
type GtkWindowSetDefaultSizeFn = unsafe extern "C" fn(*mut c_void, c_int, c_int);
type GtkWidgetSetSizeRequestFn = unsafe extern "C" fn(*mut c_void, c_int, c_int);
type GtkWindowSetPositionFn = unsafe extern "C" fn(*mut c_void, c_int);
type GtkWindowSetIconFromFileFn =
    unsafe extern "C" fn(*mut c_void, *const c_char, *mut *mut c_void) -> c_int;
type GtkContainerAddFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
type GtkWidgetShowAllFn = unsafe extern "C" fn(*mut c_void);
type GtkWidgetDestroyFn = unsafe extern "C" fn(*mut c_void);
type GtkMainFn = unsafe extern "C" fn();
type GtkMainQuitFn = unsafe extern "C" fn();

type GSignalConnectDataFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_void,
    *mut c_void,
    *const c_void,
    c_int,
) -> c_ulong;
type GObjectUnrefFn = unsafe extern "C" fn(*mut c_void);

type WebKitWebsiteDataManagerNewFn = unsafe extern "C" fn(*const c_char, ...) -> *mut c_void;
type WebKitWebContextNewWithMgrFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type WebKitWebViewNewWithContextFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type WebKitWebViewNewFn = unsafe extern "C" fn() -> *mut c_void;
type WebKitWebViewGetSettingsFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type WebKitWebViewLoadUriFn = unsafe extern "C" fn(*mut c_void, *const c_char);
type WebKitSettingsSetBoolFn = unsafe extern "C" fn(*mut c_void, c_int);

static GTK_MAIN_QUIT_PTR: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static GTK_WIDGET_DESTROY_PTR: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

unsafe extern "C" fn on_window_destroy(_widget: *mut c_void, _user_data: *mut c_void) {
    let raw = GTK_MAIN_QUIT_PTR.load(Ordering::Acquire);
    if !raw.is_null() {
        let quit: GtkMainQuitFn = std::mem::transmute(raw);
        quit();
    }
}

unsafe extern "C" fn on_webview_close(_webview: *mut c_void, window: *mut c_void) {
    let raw = GTK_WIDGET_DESTROY_PTR.load(Ordering::Acquire);
    if !raw.is_null() && !window.is_null() {
        let destroy: GtkWidgetDestroyFn = std::mem::transmute(raw);
        destroy(window);
    }
}

fn dlopen_any(candidates: &[&str]) -> Result<*mut c_void, String> {
    let mut last_err = String::new();
    for name in candidates {
        let c_name = CString::new(*name).map_err(|_| format!("非法库名: {name}"))?;
        let handle = unsafe { libc::dlopen(c_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if !handle.is_null() {
            return Ok(handle);
        }
        let err_ptr = unsafe { libc::dlerror() };
        if !err_ptr.is_null() {
            last_err = unsafe { CStr::from_ptr(err_ptr) }
                .to_string_lossy()
                .into_owned();
        }
    }
    Err(format!(
        "无法加载系统图形库（尝试过 {}）: {}",
        candidates.join(", "),
        last_err
    ))
}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &str) -> Result<T, String> {
    let c_name = CString::new(name).map_err(|_| format!("非法符号名: {name}"))?;
    let ptr = libc::dlsym(handle, c_name.as_ptr());
    if ptr.is_null() {
        return Err(format!("系统库缺少所需符号: {name}"));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

unsafe fn load_opt_sym<T: Copy>(handle: *mut c_void, name: &str) -> Option<T> {
    let c_name = CString::new(name).ok()?;
    let ptr = libc::dlsym(handle, c_name.as_ptr());
    if ptr.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&ptr))
    }
}

fn ensure_icon_file(data_dir: &Path) -> Option<CString> {
    let icon_path = data_dir.join("icon.png");
    let needs_write = std::fs::metadata(&icon_path)
        .map(|m| m.len() != APP_ICON_PNG.len() as u64)
        .unwrap_or(true);
    if needs_write {
        let _ = std::fs::create_dir_all(data_dir);
        let _ = std::fs::write(&icon_path, APP_ICON_PNG);
    }
    CString::new(icon_path.to_string_lossy().as_bytes()).ok()
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_chromium_binary() -> Option<PathBuf> {
    const CANDIDATES: &[&str] = &[
        "google-chrome-stable",
        "google-chrome",
        "chromium",
        "chromium-browser",
        "microsoft-edge-stable",
        "microsoft-edge",
        "brave-browser",
        "vivaldi-stable",
        "vivaldi",
    ];
    for name in CANDIDATES {
        if let Some(bin) = find_in_path(name) {
            return Some(bin);
        }
    }
    for abs in [
        "/usr/bin/google-chrome-stable",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ] {
        let p = Path::new(abs);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    // Deepin / UOS 内置 Chromium 浏览器（仅在确认对应 Chromium 主体存在时采用）
    if Path::new("/usr/share/browser/browser").is_file() {
        if let Some(bin) = find_in_path("browser") {
            return Some(bin);
        }
        let p = Path::new("/usr/bin/browser");
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn singleton_lock_is_live(profile_dir: &Path) -> bool {
    let lock = profile_dir.join("SingletonLock");
    let Ok(target) = std::fs::read_link(&lock) else {
        return false;
    };
    let text = target.to_string_lossy();
    let Some((_, pid_str)) = text.rsplit_once('-') else {
        return false;
    };
    let Ok(pid) = pid_str.parse::<i32>() else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    Path::new(&format!("/proc/{pid}")).exists()
}

fn try_run_chromium_app_window(base_url: &str, data_dir: &Path) -> Option<Result<(), String>> {
    let pref = std::env::var("HGHUBX_WEBVIEW")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if matches!(pref.as_str(), "webkit" | "webkitgtk" | "gtk") {
        return None;
    }
    let bin = find_chromium_binary()?;

    let base_profile = data_dir.join("chromium-app");
    let _ = std::fs::create_dir_all(&base_profile);
    let profile_dir = if singleton_lock_is_live(&base_profile) {
        let fallback = data_dir.join(format!("chromium-app-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&fallback);
        fallback
    } else {
        // 清理上次异常退出遗留的死锁文件，避免 Chromium 启动失败
        let _ = std::fs::remove_file(base_profile.join("SingletonLock"));
        base_profile
    };
    let first_run = profile_dir.join("First Run");
    if !first_run.exists() {
        let _ = std::fs::write(&first_run, b"");
    }

    let mut cmd = Command::new(&bin);
    cmd.arg(format!("--app={base_url}"))
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--class=HGhubX")
        .arg("--window-size=1200,820")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--no-proxy-server")
        .arg("--autoplay-policy=no-user-gesture-required")
        .arg("--disable-features=TranslateUI")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match cmd.spawn() {
        Ok(mut child) => {
            let _ = child.wait();
            if profile_dir != data_dir.join("chromium-app") {
                let _ = std::fs::remove_dir_all(&profile_dir);
            }
            Some(Ok(()))
        }
        Err(_) => None,
    }
}

pub fn run_desktop_window(base_url: &str, data_dir: &Path) -> Result<(), String> {
    if let Some(res) = try_run_chromium_app_window(base_url, data_dir) {
        return res;
    }
    run_webkit_desktop_window(base_url, data_dir)
}

fn run_webkit_desktop_window(base_url: &str, data_dir: &Path) -> Result<(), String> {
    let glib = dlopen_any(&["libglib-2.0.so.0", "libglib-2.0.so"])?;
    let gobject = dlopen_any(&["libgobject-2.0.so.0", "libgobject-2.0.so"])?;
    let gtk = dlopen_any(&["libgtk-3.so.0", "libgtk-3.so"])?;
    let webkit = dlopen_any(&[
        "libwebkit2gtk-4.1.so.0",
        "libwebkit2gtk-4.0.so.37",
        "libwebkit2gtk-4.1.so",
        "libwebkit2gtk-4.0.so",
    ])?;

    unsafe {
        let g_set_prgname: Option<GSetStrFn> = load_opt_sym(glib, "g_set_prgname");
        let g_set_app_name: Option<GSetStrFn> = load_opt_sym(glib, "g_set_application_name");

        let g_signal_connect_data: GSignalConnectDataFn =
            load_sym(gobject, "g_signal_connect_data")?;
        let g_object_unref: Option<GObjectUnrefFn> = load_opt_sym(gobject, "g_object_unref");

        let gtk_init_check: GtkInitCheckFn = load_sym(gtk, "gtk_init_check")?;
        let gtk_window_new: GtkWindowNewFn = load_sym(gtk, "gtk_window_new")?;
        let gtk_window_set_title: GtkWindowSetTitleFn = load_sym(gtk, "gtk_window_set_title")?;
        let gtk_window_set_default_size: GtkWindowSetDefaultSizeFn =
            load_sym(gtk, "gtk_window_set_default_size")?;
        let gtk_widget_set_size_request: GtkWidgetSetSizeRequestFn =
            load_sym(gtk, "gtk_widget_set_size_request")?;
        let gtk_window_set_position: Option<GtkWindowSetPositionFn> =
            load_opt_sym(gtk, "gtk_window_set_position");
        let gtk_window_set_icon_from_file: Option<GtkWindowSetIconFromFileFn> =
            load_opt_sym(gtk, "gtk_window_set_icon_from_file");
        let gtk_container_add: GtkContainerAddFn = load_sym(gtk, "gtk_container_add")?;
        let gtk_widget_show_all: GtkWidgetShowAllFn = load_sym(gtk, "gtk_widget_show_all")?;
        let gtk_widget_destroy: GtkWidgetDestroyFn = load_sym(gtk, "gtk_widget_destroy")?;
        let gtk_main: GtkMainFn = load_sym(gtk, "gtk_main")?;
        let gtk_main_quit: GtkMainQuitFn = load_sym(gtk, "gtk_main_quit")?;

        let webkit_data_mgr_new: Option<WebKitWebsiteDataManagerNewFn> =
            load_opt_sym(webkit, "webkit_website_data_manager_new");
        let webkit_ctx_new_with_mgr: Option<WebKitWebContextNewWithMgrFn> =
            load_opt_sym(webkit, "webkit_web_context_new_with_website_data_manager");
        let webkit_view_new_with_ctx: Option<WebKitWebViewNewWithContextFn> =
            load_opt_sym(webkit, "webkit_web_view_new_with_context");
        let webkit_view_new: WebKitWebViewNewFn = load_sym(webkit, "webkit_web_view_new")?;
        let webkit_view_get_settings: WebKitWebViewGetSettingsFn =
            load_sym(webkit, "webkit_web_view_get_settings")?;
        let webkit_view_load_uri: WebKitWebViewLoadUriFn =
            load_sym(webkit, "webkit_web_view_load_uri")?;

        GTK_MAIN_QUIT_PTR.store(gtk_main_quit as *mut c_void, Ordering::Release);
        GTK_WIDGET_DESTROY_PTR.store(gtk_widget_destroy as *mut c_void, Ordering::Release);

        if let Some(f) = g_set_prgname {
            let prg = CString::new("hghubx").unwrap();
            f(prg.as_ptr());
        }
        if let Some(f) = g_set_app_name {
            let app = CString::new("HGhubX").unwrap();
            f(app.as_ptr());
        }

        let mut argc: c_int = 0;
        let mut argv: *mut *mut c_char = ptr::null_mut();
        if gtk_init_check(&mut argc, &mut argv) == 0 {
            return Err("无法初始化 GTK 图形界面，请确认当前处于桌面会话（DISPLAY / WAYLAND_DISPLAY）".into());
        }

        // GTK_WINDOW_TOPLEVEL = 0
        let window = gtk_window_new(0);
        if window.is_null() {
            return Err("创建 GTK 主窗口失败".into());
        }

        let title = CString::new("HGhubX").unwrap();
        gtk_window_set_title(window, title.as_ptr());
        gtk_window_set_default_size(window, 1200, 820);
        gtk_widget_set_size_request(window, 380, 600);
        if let Some(set_pos) = gtk_window_set_position {
            // GTK_WIN_POS_CENTER = 1
            set_pos(window, 1);
        }
        if let (Some(set_icon), Some(icon_cstr)) =
            (gtk_window_set_icon_from_file, ensure_icon_file(data_dir))
        {
            let _ = set_icon(window, icon_cstr.as_ptr(), ptr::null_mut());
        }

        // 将 WebKit2GTK 的 localStorage / IndexedDB / 缓存持久化到应用数据目录，避免重启丢失偏好与收藏
        let webview_dir = data_dir.join("webview");
        let wv_data_dir = webview_dir.join("data");
        let wv_cache_dir = webview_dir.join("cache");
        let _ = std::fs::create_dir_all(&wv_data_dir);
        let _ = std::fs::create_dir_all(&wv_cache_dir);

        let webview = if let (Some(mgr_new), Some(ctx_new), Some(view_new_ctx)) =
            (webkit_data_mgr_new, webkit_ctx_new_with_mgr, webkit_view_new_with_ctx)
        {
            let k_data = CString::new("base-data-directory").unwrap();
            let k_cache = CString::new("base-cache-directory").unwrap();
            let v_data = CString::new(wv_data_dir.to_string_lossy().as_bytes()).unwrap();
            let v_cache = CString::new(wv_cache_dir.to_string_lossy().as_bytes()).unwrap();
            let mgr = mgr_new(
                k_data.as_ptr(),
                v_data.as_ptr(),
                k_cache.as_ptr(),
                v_cache.as_ptr(),
                ptr::null::<c_char>(),
            );
            if !mgr.is_null() {
                let ctx = ctx_new(mgr);
                if let Some(unref) = g_object_unref {
                    unref(mgr);
                }
                if !ctx.is_null() {
                    let view = view_new_ctx(ctx);
                    if let Some(unref) = g_object_unref {
                        unref(ctx);
                    }
                    view
                } else {
                    webkit_view_new()
                }
            } else {
                webkit_view_new()
            }
        } else {
            webkit_view_new()
        };

        if webview.is_null() {
            return Err("初始化 WebKit2GTK WebView 失败".into());
        }

        let settings = webkit_view_get_settings(webview);
        if !settings.is_null() {
            let enable_bool = |sym: &str, val: bool| {
                if let Some(f) = load_opt_sym::<WebKitSettingsSetBoolFn>(webkit, sym) {
                    f(settings, if val { 1 } else { 0 });
                }
            };
            enable_bool("webkit_settings_set_enable_javascript", true);
            enable_bool("webkit_settings_set_enable_mediasource", true);
            enable_bool("webkit_settings_set_enable_webaudio", true);
            enable_bool("webkit_settings_set_enable_webgl", true);
            enable_bool("webkit_settings_set_enable_fullscreen", true);
            enable_bool("webkit_settings_set_media_playback_requires_user_gesture", false);
            enable_bool(
                "webkit_settings_set_javascript_can_open_windows_automatically",
                true,
            );
            let devtools = cfg!(debug_assertions)
                || std::env::var("HGHUBX_DEVTOOLS")
                    .ok()
                    .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
            if devtools {
                enable_bool("webkit_settings_set_enable_developer_extras", true);
            }
        }

        gtk_container_add(window, webview);

        let sig_destroy = CString::new("destroy").unwrap();
        g_signal_connect_data(
            window,
            sig_destroy.as_ptr(),
            on_window_destroy as *const c_void,
            ptr::null_mut(),
            ptr::null(),
            0,
        );

        let sig_close = CString::new("close").unwrap();
        g_signal_connect_data(
            webview,
            sig_close.as_ptr(),
            on_webview_close as *const c_void,
            window,
            ptr::null(),
            0,
        );

        let uri = CString::new(base_url).map_err(|_| "无效的本地服务地址".to_string())?;
        webkit_view_load_uri(webview, uri.as_ptr());

        gtk_widget_show_all(window);
        gtk_main();
    }

    Ok(())
}
