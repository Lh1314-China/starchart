import { useEffect, useState } from "react";
import ArchivePage from "./pages/ArchivePage";
import ChatPage from "./pages/ChatPage";
import IntegrationsPage from "./pages/IntegrationsPage";
import PlanPage from "./pages/PlanPage";
import SearchPage from "./pages/SearchPage";
import SettingsPage from "./pages/SettingsPage";
import { useProviders } from "./stores/providers";

type PageId = "chat" | "search" | "archive" | "plan" | "integrations" | "settings";

interface NavItem {
  id: PageId;
  label: string;
  icon: string;
}

const NAV: NavItem[] = [
  { id: "chat", label: "对话", icon: "💬" },
  { id: "search", label: "检索", icon: "🔎" },
  { id: "archive", label: "档案", icon: "🗂" },
  { id: "integrations", label: "接入", icon: "🔌" },
  { id: "plan", label: "策划", icon: "📋" },
  { id: "settings", label: "设置", icon: "⚙️" },
];

export default function App() {
  const [page, setPage] = useState<PageId>("chat");
  const loadProviders = useProviders((s) => s.load);

  useEffect(() => {
    void loadProviders();
  }, [loadProviders]);

  return (
    <div className="app">
      <aside className="sidebar">
        <div className="brand">
          <span className="brand-mark">✦</span>
          <div>
            <div className="brand-name">星图</div>
            <div className="brand-sub">StarChart · v0.2</div>
          </div>
        </div>

        <nav className="nav">
          {NAV.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`nav-item${page === item.id ? " active" : ""}`}
              title={item.label}
              onClick={() => setPage(item.id)}
            >
              <span className="nav-icon">{item.icon}</span>
              <span className="nav-label">{item.label}</span>
            </button>
          ))}
        </nav>

        <div className="sidebar-foot">
          <div>A3 · M2 · M3 · M4</div>
          <div className="muted">数据只在本机</div>
        </div>
      </aside>

      <main className="main">
        {page === "chat" && <ChatPage />}
        {page === "search" && <SearchPage />}
        {page === "archive" && <ArchivePage />}
        {page === "plan" && <PlanPage />}
        {page === "integrations" && <IntegrationsPage onOpenArchive={() => setPage("archive")} />}
        {page === "settings" && <SettingsPage />}
      </main>
    </div>
  );
}
