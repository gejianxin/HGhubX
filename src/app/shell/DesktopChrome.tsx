import { Button } from "../../shared/ui/ios/controls";
import { useId, useState } from "react";
import { useStore, type Tab } from "../../shared/model/store";
import { APP_VERSION } from "../../shared/api/api";
import { Avatar } from "../../shared/ui/ui";
import { ActiveSourcePill } from "../../shared/ui/ActiveSourcePill";
import AppUpdateDot from "../../shared/ui/AppUpdateDot";
import DownloadSheet from "../../shared/ui/DownloadSheet";
import { useDownloads } from "../../downloads";
import {
  IDownload, IGrid, IGridF, IHome, IHomeF, IMoon, ISearch, ISettings, ISidebar,
  ISun, ITrophy, IUser, IUserF, Logo,
} from "../../shared/ui/icons";
import { tr } from "../../shared/i18n";
import { useLongPress } from "../../shared/ui/hooks/useLongPress";
import "./desktop-chrome.css";

export function DesktopTitleBar({ collapsed, onToggle }: { collapsed: boolean; onToggle: () => void }) {
  const { theme, setTheme, setTab, theater, setTheater, capabilities } = useStore();
  const [downloadOpen, setDownloadOpen] = useState(false);

  return (
    <>
    <header className="win-titlebar">
      <div className="win-wordmark">
        <Logo size={24} />
        <span>HG<span className="win-wordmark-light">hub</span>X</span>
      </div>
      <Button className="win-caption-tool" aria-label={collapsed || theater ? tr("app.expandSidebar") : tr("app.collapseSidebar")}
        onClick={() => { if (theater) { setTheater(false); if (collapsed) onToggle(); } else onToggle(); }}>
        <ISidebar size={17} strokeWidth={1.7} />
      </Button>
      <div className="win-drag-region" />
      <Button className="win-caption-tool" aria-label="下载管理" title="下载管理" onClick={() => setDownloadOpen(true)}>
        <IDownload size={17} strokeWidth={1.7} />
      </Button>
      <Button className="win-caption-tool" aria-label={tr("app.switchAppearance")} onClick={() => setTheme(theme === "dark" ? "light" : "dark")}>
        {theme === "dark" ? <ISun size={17} strokeWidth={1.7} /> : <IMoon size={17} strokeWidth={1.7} />}
      </Button>
      {capabilities.search && theater && (
        <Button className="win-caption-tool" aria-label={tr("common.search")} onClick={() => setTab("search")}>
          <ISearch size={17} strokeWidth={1.7} />
        </Button>
      )}
    </header>
    <DownloadSheet open={downloadOpen} onClose={() => setDownloadOpen(false)} />
    </>
  );
}

export function DesktopRail({ collapsed, onOpenSourceSwitcher }: { collapsed: boolean; onOpenSourceSwitcher?: () => void }) {
  const updateDescription = useId();
  const { tab, setTab, user, setLoginOpen, openRootPage, platform, stack, capabilities, activeSource } = useStore();
  const [downloadOpen, setDownloadOpen] = useState(false);
  const { tasks: downloadTasks } = useDownloads();
  const activeDownloads = downloadTasks.filter((t) => t.status === "queued" || t.status === "downloading").length;
  const homeLongPress = useLongPress({
    enabled: Boolean(onOpenSourceSwitcher),
    onLongPress: () => onOpenSourceSwitcher?.(),
    allowContextMenu: false,
    allowKeyboardMenu: true,
  });
  /* 从侧栏进入的栈页（排行榜 / 设置）接管高亮，否则「我的」会一直亮着，看起来不像独立页面 */
  const root = stack[0];
  const railPage: "ranks" | "settings" | null =
    root?.kind === "settings" ? "settings" : root?.kind === "ranks" ? "ranks" : null;
  const onTab = (key: Tab | "search") => !stack.length && tab === key;
  const onOriginTab = (key: Tab | "search") => stack.length > 0 && railPage === null && tab === key;
  const canCategory = capabilities.catalog.categories || capabilities.catalog.tags || capabilities.catalog.rankings || capabilities.catalog.authors || capabilities.posts || Boolean(activeSource?.catalog?.channels?.some((c) => (c.kind === "post" ? capabilities.posts : capabilities.catalog.categories)));
  const items: { key: Tab; label: string; Icon: typeof IHome; Filled: typeof IHomeF }[] = [
    ...(capabilities.home ? [{ key: "home" as const, label: tr("nav.home"), Icon: IHome, Filled: IHomeF }] : []),
    ...(canCategory ? [{ key: "category" as const, label: tr("nav.categories"), Icon: IGrid, Filled: IGridF }] : []),
    { key: "profile", label: tr("nav.profile"), Icon: IUser, Filled: IUserF },
  ];
  return (
    <>
    <nav className={`win-sidebar ${collapsed ? "is-compact" : ""}`} aria-label={tr("app.mainNavigation")}>
      <div className="win-sidebar-inner">
        <ActiveSourcePill variant="sidebar" collapsed={collapsed} onClick={onOpenSourceSwitcher} />
        {capabilities.search && (
          <Button className={`win-search-launch ${onTab("search") ? "is-selected" : onOriginTab("search") ? "is-ancestor" : ""}`}
            onClick={() => setTab("search")} aria-label={tr("common.search")}>
            <span className="win-nav-symbol"><ISearch size={18} strokeWidth={1.7} /></span>
            <span className="win-nav-copy">{tr("common.search")}</span>
            <kbd className="win-nav-key">/</kbd>
          </Button>
        )}
        <div className="win-nav-items">
          {items.map(({ key, label, Icon, Filled }) => {
            const selected = onTab(key);
            const ancestor = onOriginTab(key);
            const isHome = key === "home";
            return (
              <Button key={key} aria-label={label} aria-current={selected ? "page" : undefined}
                aria-keyshortcuts={isHome && onOpenSourceSwitcher ? "Shift+F10" : undefined}
                className={`win-nav-item ${selected ? "is-selected" : ancestor ? "is-ancestor" : ""}`}
                {...(isHome ? homeLongPress.bind : {})}
                onClick={(event) => {
                  if (isHome && homeLongPress.consumeSuppressedClick(event)) return;
                  if (selected && key === "home") {
                    window.dispatchEvent(new Event("hg:home-refresh"));
                    return;
                  }
                  setTab(key);
                }}>
                <span className="win-nav-symbol">{selected || ancestor ? <Filled size={20} /> : <Icon size={20} strokeWidth={1.7} />}</span>
                <span className="win-nav-copy">{label}</span>
              </Button>
            );
          })}
          {capabilities.catalog.rankings && (
            <Button aria-label={tr("app.rankings")} className={`win-nav-item ${railPage === "ranks" ? "is-selected" : ""}`}
              aria-current={railPage === "ranks" ? "page" : undefined}
              onClick={() => { if (railPage !== "ranks" || stack.length > 1) openRootPage({ kind: "ranks" }); }}>
              <span className="win-nav-symbol"><ITrophy size={21} strokeWidth={1.7} /></span>
              <span className="win-nav-copy">{tr("app.rankings")}</span>
            </Button>
          )}
          <Button aria-label="下载管理" className="win-nav-item" onClick={() => setDownloadOpen(true)}>
            <span className="win-nav-symbol"><IDownload size={20} strokeWidth={1.7} /></span>
            <span className="win-nav-copy">{activeDownloads > 0 ? `下载 (${activeDownloads})` : "下载"}</span>
          </Button>
          <Button aria-label={tr("nav.settings")} aria-describedby={updateDescription} className={`win-nav-item ${railPage === "settings" ? "is-selected" : ""}`}
            aria-current={railPage === "settings" ? "page" : undefined}
            onClick={() => { if (railPage !== "settings" || stack.length > 1) openRootPage({ kind: "settings" }); }}>
            <span className="win-nav-symbol relative"><ISettings size={21} strokeWidth={1.7} /><AppUpdateDot descriptionId={updateDescription} /></span>
            <span className="win-nav-copy">{tr("nav.settings")}</span>
          </Button>
        </div>
        <div className="win-sidebar-bottom">
          <Button aria-label={capabilities.account ? tr("app.accountAndProfile") : tr("account.localLibrary")} className="win-account" onClick={() => { setTab("profile"); if (capabilities.account && !user) setLoginOpen(true); }}>
            <Avatar size={34} hue={220} name={user?.nickname} icon={user ? undefined : <IUser size={17} />} />
            <span className="win-account-copy">
              <strong>{capabilities.account ? (user?.nickname || tr("account.signInToHghubx")) : tr("account.localLibrary")}</strong>
            </span>
          </Button>
          <span className="win-sidebar-version">HGhubX for {platform === "macos" ? "macOS" : platform === "linux" ? "Linux" : "Windows"} {APP_VERSION}</span>
        </div>
      </div>
    </nav>
    <DownloadSheet open={downloadOpen} onClose={() => setDownloadOpen(false)} />
    </>
  );
}
