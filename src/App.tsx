import { useEffect, useState } from "react";
import { AppProvider, useApp } from "./state";
import { api, CORE_NAMES } from "./api";
import Home from "./pages/Home";
import Proxies from "./pages/Proxies";
import Profiles from "./pages/Profiles";
import Connections from "./pages/Connections";
import Rules from "./pages/Rules";
import Logs from "./pages/Logs";
import SettingsPage from "./pages/Settings";
import Apps from "./pages/Apps";
import Routes from "./pages/Routes";
import Chains from "./pages/Chains";
import RealIp from "./pages/RealIp";
import Tailscale from "./pages/Tailscale";
import ImportDialog from "./ImportDialog";
import CommandPalette, { PALETTE_KEY } from "./CommandPalette";
import { setLang, t } from "./i18n";

const PAGES = [
  { key: "home", label: "概览", icon: "◎", el: Home },
  { key: "proxies", label: "代理", icon: "⇄", el: Proxies },
  { key: "profiles", label: "订阅", icon: "☰", el: Profiles },
  { key: "connections", label: "连接", icon: "⌁", el: Connections },
  { key: "rules", label: "规则", icon: "≡", el: Rules },
  { key: "apps", label: "应用分流", icon: "⊞", el: Apps },
  { key: "routes", label: "域名分流", icon: "◈", el: Routes },
  { key: "chains", label: "链式代理", icon: "⋈", el: Chains },
  { key: "realip", label: "真实 IP", icon: "◇", el: RealIp },
  { key: "tailscale", label: "Tailscale 组网", icon: "⛓", el: Tailscale },
  { key: "logs", label: "日志", icon: "▤", el: Logs },
  { key: "settings", label: "设置", icon: "⚙", el: SettingsPage },
] as const;

export type PageKey = (typeof PAGES)[number]["key"];

function Shell() {
  // `#apps` etc. opens a page directly.
  const [page, setPage] = useState<PageKey>(() => {
    const h = window.location.hash.slice(1);
    return (PAGES.find((p) => p.key === h)?.key ?? "home") as PageKey;
  });
  const { snap, update, run } = useApp();
  const Page = PAGES.find((p) => p.key === page)!.el;
  const theme = snap?.settings.theme ?? "system";
  useEffect(() => {
    // "system" follows prefers-color-scheme (styles.css).
    if (theme === "system") delete document.documentElement.dataset.theme;
    else document.documentElement.dataset.theme = theme;
  }, [theme]);
  return (
    <div className="app">
      <aside className="sidebar">
        <div className="brand">
          <span className="logo" />
          <span>Prism</span>
        </div>
        <nav>
          {PAGES.map((p) => (
            <button key={p.key} className={`nav ${page === p.key ? "active" : ""}`} onClick={() => setPage(p.key)}>
              <span className="nav-icon">{p.icon}</span>
              {t(p.label)}
            </button>
          ))}
        </nav>
        {update && (
          <button className="update-badge" onClick={() => setPage("settings")} title={t("去设置页安装")}>
            {t("发现新版本 v{v}", { v: update.version })}
          </button>
        )}
        <button className="palette-hint" onClick={() => window.dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true }))}>
          <span>{t("搜索 / 命令")}</span>
          <kbd>{PALETTE_KEY}</kbd>
        </button>
        <div className="side-status">
          <span className={`dot ${snap?.running ? "on" : ""}`} />
          {snap?.running ? t("{core} 运行中", { core: t(CORE_NAMES[snap.running]) }) : t("内核未运行")}
        </div>
      </aside>
      <main className="main">
        {snap?.kill_switch_rescue && (
          <div className="notice row wrap" style={{ color: "var(--bad)" }}>
            <b>{t("TUN 服务没有响应，断网保护可能仍在拦截网络。")}</b>
            <span className="spacer" />
            <button className="btn sm" onClick={() => run(() => api.killSwitchRescue("restart"), t("TUN 服务已重启"))}>
              {t("重启服务")}
            </button>
            <button className="btn sm danger" onClick={() => run(() => api.killSwitchRescue("release"), t("已解除拦截"))}>
              {t("解除拦截")}
            </button>
          </div>
        )}
        {snap?.kill_switch_error && (
          <div className="notice row wrap" style={{ color: "var(--bad)" }}>
            <b>{t("断网保护异常：{error}", { error: snap.kill_switch_error })}</b>
          </div>
        )}
        {snap?.kill_switch_blocking && (
          <div className="notice row wrap" style={{ color: "var(--bad)" }}>
            <b>{t("断网保护已生效：内核已退出，网络被拦截。")}</b>
            <span className="spacer" />
            <button className="btn sm" onClick={() => run(api.start)}>
              {t("重启内核")}
            </button>
            <button className="btn sm danger" onClick={() => run(api.releaseKillSwitch, t("已解除拦截"))}>
              {t("解除拦截")}
            </button>
          </div>
        )}
        <Page go={setPage} />
      </main>
      <ImportDialog go={setPage} />
      <CommandPalette pages={PAGES} go={setPage} />
    </div>
  );
}

/** Re-renders everything when the interface language changes. */
function Localized() {
  const { snap } = useApp();
  const lang = snap?.settings.lang ?? "zh";
  setLang(lang);
  return <Shell key={lang} />;
}

export default function App() {
  return (
    <AppProvider>
      <Localized />
    </AppProvider>
  );
}
