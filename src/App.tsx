import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  AlertCircle,
  Bell,
  Bot,
  Check,
  CheckCircle2,
  Copy,
  Download,
  Eye,
  EyeOff,
  Laptop,
  LayoutDashboard,
  Loader2,
  Moon,
  PanelLeft,
  Play,
  PlugZap,
  RefreshCw,
  Save,
  Search,
  Send,
  ShieldCheck,
  Sliders,
  Smartphone,
  Sun,
  Trash2,
  Unlink,
  Wifi,
  WifiOff,
  Zap,
} from "lucide-react";
import { bridgeApi } from "./lib/bridge-api";
import type { AppConfigDto, DashboardState, UpdateStateSnapshot, WorkMode } from "./lib/types";
import { cn } from "./lib/utils";
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Switch,
} from "./components/ui/primitives";
import { CommandPalette, type CommandItem } from "./components/layout/CommandPalette";

type NavPage = "overview" | "logs" | "feishu" | "system";

const MODE_META: Record<
  WorkMode,
  { title: string; badge: string; desc: string; icon: React.ReactNode }
> = {
  remote: {
    title: "远程值守模式",
    badge: "离开电脑",
    desc: "AI 每完成一步或提问时推送飞书卡片，并等待手机批准或打字指令后继续执行。",
    icon: <Smartphone className="h-4 w-4" />,
  },
  notify_only: {
    title: "仅通知模式",
    badge: "不阻塞电脑",
    desc: "AI 完成回合时向安卓飞书发送进度卡片，不挂起电脑端对话。",
    icon: <Bell className="h-4 w-4" />,
  },
  paused: {
    title: "电脑前专注模式",
    badge: "暂停推送",
    desc: "人在电脑前操作：暂停飞书推送并立即释放所有挂起等待。",
    icon: <Laptop className="h-4 w-4" />,
  },
};

const EMPTY_CONFIG: AppConfigDto = {
  feishu_app_id: "",
  feishu_app_secret: "",
  feishu_domain: "https://open.feishu.cn",
  pairing_code: "",
  wait_timeout_sec: 1800,
  bridge_port: 18765,
  prevent_sleep: true,
  auto_start: false,
  close_to_tray: true,
  command_guard: false,
  continuation_model: "pro",
  update_base_url: "",
  update_app_slug: "feishu-sync-admin",
  update_channel: "stable",
  auto_check_update: true,
};

export default function App() {
  const [page, setPage] = useState<NavPage>("overview");
  const [collapsed, setCollapsed] = useState(false);
  const [dark, setDark] = useState(() => {
    const saved = localStorage.getItem("feishu_admin_theme");
    return saved ? saved === "dark" : true;
  });
  const [cmdOpen, setCmdOpen] = useState(false);

  const [state, setState] = useState<DashboardState | null>(null);
  const [updateState, setUpdateState] = useState<UpdateStateSnapshot | null>(null);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadErr, setLoadErr] = useState<string | null>(null);

  const [formCfg, setFormCfg] = useState<AppConfigDto>(EMPTY_CONFIG);
  const [formDirty, setFormDirty] = useState(false);
  const [showSecret, setShowSecret] = useState(false);
  const [saving, setSaving] = useState(false);

  const [pcReplies, setPcReplies] = useState<Record<string, string>>({});
  const [logFilter, setLogFilter] = useState<"all" | "feishu" | "hook" | "error">("all");
  const [logQuery, setLogQuery] = useState("");
  const [copiedToken, setCopiedToken] = useState<string | null>(null);
  const [toast, setToast] = useState<{ text: string; kind: "ok" | "err" } | null>(null);

  useEffect(() => {
    const root = document.documentElement;
    if (dark) {
      root.classList.add("dark");
      localStorage.setItem("feishu_admin_theme", "dark");
    } else {
      root.classList.remove("dark");
      localStorage.setItem("feishu_admin_theme", "light");
    }
  }, [dark]);

  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setCmdOpen((v) => !v);
      }
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, []);

  const notify = useCallback((text: string, kind: "ok" | "err" = "ok") => {
    setToast({ text, kind });
    setTimeout(() => {
      setToast((prev) => (prev?.text === text ? null : prev));
    }, 3400);
  }, []);

  const fetchState = useCallback(async () => {
    try {
      const [data, upd] = await Promise.all([
        bridgeApi.getDashboardState(),
        bridgeApi.getUpdateState().catch(() => null),
      ]);
      setState(data);
      if (upd) {
        setUpdateState(upd);
      }
      setLoadErr(null);
      if (!formDirty) {
        setFormCfg(data.config);
      }
    } catch (err) {
      setLoadErr(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [formDirty]);

  useEffect(() => {
    fetchState();
    const timer = setInterval(fetchState, 1500);
    return () => clearInterval(timer);
  }, [fetchState]);

  const handleModeChange = async (mode: WorkMode) => {
    try {
      await bridgeApi.setWorkMode(mode);
      notify(`已切换为：${MODE_META[mode].title}`);
      fetchState();
    } catch (err) {
      notify(`切换失败：${err}`, "err");
    }
  };

  const handleSaveConfig = async (nextCfg?: AppConfigDto) => {
    const target = nextCfg ?? formCfg;
    setSaving(true);
    try {
      const msg = await bridgeApi.saveConfig(target);
      setFormCfg(target);
      setFormDirty(false);
      notify(msg || "配置已保存并应用");
      fetchState();
    } catch (err) {
      notify(`保存失败：${err}`, "err");
    } finally {
      setSaving(false);
    }
  };

  const handleSystemSwitch = async (patch: Partial<AppConfigDto>) => {
    const merged = { ...(state?.config ?? formCfg), ...patch };
    await handleSaveConfig(merged);
  };

  const handleSendTest = async () => {
    try {
      const msg = await bridgeApi.sendTestCard();
      notify(msg);
    } catch (err) {
      notify(`${err}`, "err");
    }
  };

  const handleCheckUpdate = async () => {
    setCheckingUpdate(true);
    try {
      const res = await bridgeApi.checkForUpdates();
      setUpdateState(res);
      notify(res.message || "已完成更新检查");
    } catch (err) {
      notify(`${err}`, "err");
    } finally {
      setCheckingUpdate(false);
    }
  };

  const handleDownloadUpdate = async () => {
    try {
      const res = await bridgeApi.downloadUpdate();
      setUpdateState(res);
      notify(res.message || "更新包已校验就绪");
    } catch (err) {
      notify(`${err}`, "err");
      fetchState();
    }
  };

  const handleInstallUpdate = async () => {
    try {
      const msg = await bridgeApi.installDownloadedUpdate();
      notify(msg);
    } catch (err) {
      notify(`安装失败：${err}`, "err");
    }
  };

  const copySnippet = (val: string) => {
    navigator.clipboard.writeText(val);
    setCopiedToken(val);
    setTimeout(() => setCopiedToken(null), 1500);
  };

  const commandItems: CommandItem[] = useMemo(
    () => [
      {
        id: "nav-overview",
        group: "页面导航",
        label: "前往：总览仪表盘",
        icon: <LayoutDashboard className="h-4 w-4" />,
        onSelect: () => setPage("overview"),
      },
      {
        id: "nav-feishu",
        group: "页面导航",
        label: "前往：飞书机器人凭证与配置向导",
        icon: <Bot className="h-4 w-4" />,
        onSelect: () => setPage("feishu"),
      },
      {
        id: "nav-logs",
        group: "页面导航",
        label: "前往：交互与审计日志",
        icon: <Activity className="h-4 w-4" />,
        onSelect: () => setPage("logs"),
      },
      {
        id: "nav-sys",
        group: "页面导航",
        label: "前往：系统托盘、防休眠与全局钩子设置",
        icon: <Sliders className="h-4 w-4" />,
        onSelect: () => setPage("system"),
      },
      {
        id: "act-remote",
        group: "快捷操作",
        label: "切换模式：远程值守（离开电脑）",
        icon: <Smartphone className="h-4 w-4" />,
        onSelect: () => handleModeChange("remote"),
      },
      {
        id: "act-notify",
        group: "快捷操作",
        label: "切换模式：仅通知（不阻塞电脑）",
        icon: <Bell className="h-4 w-4" />,
        onSelect: () => handleModeChange("notify_only"),
      },
      {
        id: "act-pc",
        group: "快捷操作",
        label: "切换模式：电脑前专注模式（暂停并释放等待）",
        icon: <Laptop className="h-4 w-4" />,
        onSelect: () => handleModeChange("paused"),
      },
      {
        id: "act-test",
        group: "快捷操作",
        label: "向安卓飞书发送测试控制卡片",
        icon: <Send className="h-4 w-4" />,
        onSelect: handleSendTest,
      },
      {
        id: "act-update",
        group: "快捷操作",
        label: "检查软件新版本（jygyt_web 更新平台）",
        icon: <Download className="h-4 w-4" />,
        onSelect: () => {
          setPage("system");
          handleCheckUpdate();
        },
      },
      {
        id: "act-theme",
        group: "外观",
        label: dark ? "切换为浅色主题 (Light)" : "切换为深色主题 (Dark)",
        icon: dark ? <Sun className="h-4 w-4" /> : <Moon className="h-4 w-4" />,
        onSelect: () => setDark((d) => !d),
      },
    ],
    [dark]
  );

  const wsBadge = () => {
    const ws = state?.ws_state ?? "disconnected";
    if (ws === "connected") {
      return (
        <Badge variant="success">
          <Wifi className="h-3 w-3" /> 长连接在线
        </Badge>
      );
    }
    if (ws === "connecting") {
      return (
        <Badge variant="warning">
          <Loader2 className="h-3 w-3 animate-spin" /> 正在连接飞书
        </Badge>
      );
    }
    if (ws === "error") {
      return (
        <Badge variant="destructive">
          <AlertCircle className="h-3 w-3" /> 连接异常
        </Badge>
      );
    }
    return (
      <Badge variant="outline">
        <WifiOff className="h-3 w-3" /> 待配置凭证
      </Badge>
    );
  };

  const navEntries: {
    group: string;
    items: { id: NavPage; label: string; icon: React.ReactNode; dot?: boolean; count?: number }[];
  }[] = [
    {
      group: "控制台",
      items: [
        {
          id: "overview",
          label: "总览仪表盘",
          icon: <LayoutDashboard className="h-4 w-4" />,
          count: state?.pending_list?.length ?? (state?.pending ? 1 : 0),
        },
        {
          id: "logs",
          label: "交互与审计日志",
          icon: <Activity className="h-4 w-4" />,
        },
      ],
    },
    {
      group: "配置与系统",
      items: [
        {
          id: "feishu",
          label: "飞书机器人配置",
          icon: <Bot className="h-4 w-4" />,
          dot: !state?.config.feishu_app_id,
        },
        {
          id: "system",
          label: "系统与全局钩子",
          icon: <Sliders className="h-4 w-4" />,
          dot:
            updateState?.status === "available" ||
            updateState?.status === "ready",
        },
      ],
    },
  ];

  const filteredLogs = useMemo(() => {
    const list = state?.logs ?? [];
    return list.filter((item) => {
      if (logFilter === "feishu" && item.category !== "feishu") return false;
      if (logFilter === "hook" && item.category !== "hook") return false;
      if (logFilter === "error" && item.level !== "ERROR" && item.level !== "WARN") return false;
      if (logQuery.trim() && !item.message.toLowerCase().includes(logQuery.toLowerCase())) {
        return false;
      }
      return true;
    });
  }, [state?.logs, logFilter, logQuery]);

  const pageTitles: Record<NavPage, { title: string; subtitle: string }> = {
    overview: {
      title: "总览仪表盘",
      subtitle: "实时监控 Antigravity 任务状态、安卓飞书长连接通道与远程接力队列",
    },
    logs: {
      title: "交互与审计日志",
      subtitle: "追踪每一次飞书卡片推送、手机指令回传与 WebSocket 握手事件",
    },
    feishu: {
      title: "飞书机器人配置",
      subtitle: "配置飞书企业自建应用凭证（免公网 IP / 免内网穿透 WebSocket 模式）",
    },
    system: {
      title: "系统与全局钩子",
      subtitle: "管理 Windows 防休眠、开机自启、系统托盘行为与 Antigravity 插件状态",
    },
  };

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-background text-foreground">
      {/* Shadcn Admin Sidebar */}
      <aside
        className={cn(
          "flex shrink-0 flex-col border-r border-sidebar-border bg-sidebar text-sidebar-foreground transition-all duration-200",
          collapsed ? "w-16" : "w-60"
        )}
      >
        {/* Brand Header */}
        <div className="flex h-14 items-center gap-3 border-b border-sidebar-border px-3.5">
          <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-primary text-primary-foreground shadow-sm">
            <Zap className="h-4 w-4" />
          </div>
          {!collapsed && (
            <div className="min-w-0 flex-1">
              <div className="truncate text-sm font-semibold leading-tight">Feishu Sync</div>
              <div className="truncate text-[11px] text-muted-foreground">
                Antigravity 桌面端 v{state?.app_version || "1.0.0"}
              </div>
            </div>
          )}
        </div>

        {/* Navigation Groups */}
        <nav className="flex-1 space-y-5 overflow-y-auto px-2.5 py-4">
          {navEntries.map((section) => (
            <div key={section.group}>
              {!collapsed && (
                <div className="mb-1.5 px-2.5 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                  {section.group}
                </div>
              )}
              <div className="space-y-1">
                {section.items.map((item) => {
                  const active = page === item.id;
                  return (
                    <button
                      key={item.id}
                      title={collapsed ? item.label : undefined}
                      aria-label={item.label}
                      onClick={() => setPage(item.id)}
                      className={cn(
                        "flex w-full items-center justify-between rounded-lg px-2.5 py-2 text-sm font-medium transition-colors",
                        active
                          ? "bg-sidebar-accent text-foreground shadow-xs"
                          : "text-muted-foreground hover:bg-sidebar-accent/60 hover:text-foreground",
                        collapsed && "justify-center px-0"
                      )}
                    >
                      <span className="flex items-center gap-2.5">
                        {item.icon}
                        {!collapsed && <span>{item.label}</span>}
                      </span>
                      {!collapsed && item.count ? (
                        <span className="rounded-full bg-primary px-1.5 py-0.2 text-[11px] font-semibold text-primary-foreground">
                          {item.count}
                        </span>
                      ) : !collapsed && item.dot ? (
                        <span className="h-2 w-2 rounded-full bg-amber-500" />
                      ) : null}
                    </button>
                  );
                })}
              </div>
            </div>
          ))}
        </nav>

        {/* Sidebar Footer Status */}
        <div className="border-t border-sidebar-border p-3">
          {collapsed ? (
            <div
              className="flex justify-center"
              title={`飞书状态：${state?.ws_message || "未连接"}`}
            >
              {state?.ws_state === "connected" ? (
                <Wifi className="h-4 w-4 text-emerald-500" />
              ) : (
                <WifiOff className="h-4 w-4 text-muted-foreground" />
              )}
            </div>
          ) : (
            <div className="rounded-lg border bg-background/60 p-2.5 text-xs">
              <div className="flex items-center justify-between">
                <span className="font-medium">飞书通道</span>
                {wsBadge()}
              </div>
              <p className="mt-1.5 truncate text-[11px] text-muted-foreground">
                {state?.ws_message || "填好 App ID 后自动建立长连接"}
              </p>
            </div>
          )}
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="flex min-w-0 flex-1 flex-col">
        {/* Top Sticky Header */}
        <header className="flex h-14 shrink-0 items-center justify-between border-b bg-background/95 px-5 backdrop-blur">
          <div className="flex items-center gap-3">
            <Button
              variant="ghost"
              size="icon"
              title={collapsed ? "展开侧边栏" : "收起侧边栏"}
              aria-label="切换侧边栏"
              onClick={() => setCollapsed((c) => !c)}
            >
              <PanelLeft className="h-4 w-4" />
            </Button>
            <div className="h-4 w-[1px] bg-border" />
            <div className="flex items-center gap-2 text-sm">
              <span className="text-muted-foreground">控制台</span>
              <span className="text-muted-foreground">/</span>
              <span className="font-medium">{pageTitles[page].title}</span>
            </div>
          </div>

          <div className="flex items-center gap-2.5">
            {/* Shadcn Admin Search / Command Trigger */}
            <button
              onClick={() => setCmdOpen(true)}
              className="flex h-8 w-52 items-center justify-between rounded-md border bg-muted/40 px-2.5 text-xs text-muted-foreground transition-colors hover:bg-muted"
            >
              <span className="flex items-center gap-1.5">
                <Search className="h-3.5 w-3.5" />
                <span>搜索功能或切换模式...</span>
              </span>
              <kbd className="rounded border bg-background px-1.5 py-0.5 text-[10px] font-mono">
                Ctrl K
              </kbd>
            </button>

            {state && (
              <Badge variant={state.mode === "remote" ? "default" : "secondary"}>
                {MODE_META[state.mode].icon}
                <span>{MODE_META[state.mode].title}</span>
              </Badge>
            )}

            <Button
              variant="ghost"
              size="icon"
              title={dark ? "切换浅色模式" : "切换深色模式"}
              aria-label="切换主题"
              onClick={() => setDark((d) => !d)}
            >
              {dark ? <Sun className="h-4 w-4" /> : <Moon className="h-4 w-4" />}
            </Button>
          </div>
        </header>

        {/* Scrollable Workspace Body */}
        <main className="flex-1 overflow-y-auto p-6">
          <div className="mx-auto max-w-5xl space-y-6">
            {/* Page Heading */}
            <div className="flex flex-wrap items-end justify-between gap-4">
              <div>
                <h1 className="text-xl font-bold tracking-tight">{pageTitles[page].title}</h1>
                <p className="mt-1 text-xs text-muted-foreground">{pageTitles[page].subtitle}</p>
              </div>
              {page === "overview" && (
                <div className="flex items-center gap-2">
                  <Button variant="outline" size="sm" onClick={handleSendTest}>
                    <Send className="h-3.5 w-3.5" />
                    发送手机测试卡片
                  </Button>
                </div>
              )}
            </div>

            {loadErr && (
              <Card className="border-destructive/50 bg-destructive/10">
                <CardContent className="flex items-center gap-3 p-4 text-xs text-destructive">
                  <AlertCircle className="h-4 w-4 shrink-0" />
                  <span>无法读取本地桥接状态：{loadErr}</span>
                </CardContent>
              </Card>
            )}

            {loading && !state ? (
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
                {[1, 2, 3, 4].map((i) => (
                  <Card key={i} className="h-28 animate-pulse bg-muted/40" />
                ))}
              </div>
            ) : null}

            {/* ================= PAGE 1: OVERVIEW ================= */}
            {page === "overview" && state && (
              <>
                {(updateState?.status === "available" || updateState?.status === "ready") &&
                  updateState.release && (
                    <Card
                      className={
                        updateState.release.forceUpdate
                          ? "border-destructive/50 bg-destructive/5"
                          : "border-primary/40 bg-primary/5"
                      }
                    >
                      <CardContent className="flex flex-wrap items-center justify-between gap-4 p-4">
                        <div className="flex items-start gap-3">
                          <Download className="mt-0.5 h-5 w-5 text-primary" />
                          <div>
                            <div className="flex items-center gap-2 text-sm font-semibold">
                              <span>
                                发现新版本 v{updateState.release.latestVersion}
                              </span>
                              {updateState.release.forceUpdate && (
                                <Badge variant="destructive">强制更新</Badge>
                              )}
                              <Badge variant="outline">{updateState.release.channel}</Badge>
                            </div>
                            <p className="mt-0.5 text-xs text-muted-foreground">
                              {updateState.message}
                            </p>
                          </div>
                        </div>
                        <div className="flex items-center gap-2">
                          {updateState.status === "ready" ? (
                            <Button size="sm" onClick={handleInstallUpdate}>
                              立即安装并重启
                            </Button>
                          ) : (
                            <Button size="sm" onClick={() => setPage("system")}>
                              查看更新详情 →
                            </Button>
                          )}
                        </div>
                      </CardContent>
                    </Card>
                  )}

                {!state.config.feishu_app_id && (
                  <Card className="border-amber-500/40 bg-amber-500/5">
                    <CardContent className="flex flex-wrap items-center justify-between gap-4 p-4">
                      <div className="flex items-start gap-3">
                        <Bot className="mt-0.5 h-5 w-5 text-amber-500" />
                        <div>
                          <div className="text-sm font-semibold">尚未配置飞书机器人凭证</div>
                          <p className="mt-0.5 text-xs text-muted-foreground">
                            填入飞书自建应用的 App ID 和 App Secret 后，客户端将自动建立免公网 WebSocket 长连接。
                          </p>
                        </div>
                      </div>
                      <Button size="sm" onClick={() => setPage("feishu")}>
                        前往配置飞书 →
                      </Button>
                    </CardContent>
                  </Card>
                )}

                {/* KPI Cards */}
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
                  <Card>
                    <CardHeader className="flex flex-row items-center justify-between pb-2">
                      <CardTitle className="text-xs font-medium text-muted-foreground">
                        飞书长连接状态
                      </CardTitle>
                      <Wifi className="h-4 w-4 text-muted-foreground" />
                    </CardHeader>
                    <CardContent>
                      <div className="flex items-center gap-2">{wsBadge()}</div>
                      <p className="mt-2 truncate text-[11px] text-muted-foreground">
                        {state.ws_message}
                      </p>
                    </CardContent>
                  </Card>

                  <Card>
                    <CardHeader className="flex flex-row items-center justify-between pb-2">
                      <CardTitle className="text-xs font-medium text-muted-foreground">
                        安卓手机绑定
                      </CardTitle>
                      <Smartphone className="h-4 w-4 text-muted-foreground" />
                    </CardHeader>
                    <CardContent>
                      <div className="text-base font-bold">
                        {state.bound_chat_id ? "已绑定手机会话" : "等待首次绑定"}
                      </div>
                      <p className="mt-1 truncate font-mono text-[11px] text-muted-foreground">
                        {state.bound_chat_id
                          ? state.bound_chat_id
                          : "在手机飞书给机器人发句“你好”即可"}
                      </p>
                    </CardContent>
                  </Card>

                  <Card>
                    <CardHeader className="flex flex-row items-center justify-between pb-2">
                      <CardTitle className="text-xs font-medium text-muted-foreground">
                        防休眠与全局钩子
                      </CardTitle>
                      <ShieldCheck className="h-4 w-4 text-muted-foreground" />
                    </CardHeader>
                    <CardContent>
                      <div className="text-base font-bold">
                        {state.plugin_installed ? "全局钩子已就绪" : "插件待安装"}
                      </div>
                      <p className="mt-1 text-[11px] text-muted-foreground">
                        系统防休眠：{state.config.prevent_sleep ? "已开启" : "已关闭"} · 新会话续接：
                        {state.ls_connected ? "已就绪" : "待钩子同步"}
                      </p>
                    </CardContent>
                  </Card>

                  <Card>
                    <CardHeader className="flex flex-row items-center justify-between pb-2">
                      <CardTitle className="text-xs font-medium text-muted-foreground">
                        累计远程接力
                      </CardTitle>
                      <Activity className="h-4 w-4 text-muted-foreground" />
                    </CardHeader>
                    <CardContent>
                      <div className="text-xl font-bold tabular-nums">
                        {state.total_synced}{" "}
                        <span className="text-xs font-normal text-muted-foreground">次推进</span>
                      </div>
                      <p className="mt-1 text-[11px] text-muted-foreground tabular-nums">
                        手机回答提问：{state.total_questions} 次
                      </p>
                    </CardContent>
                  </Card>
                </div>

                {/* Active Pending Actions (multi-workspace) or Queue Status */}
                {(state.pending_list?.length ? state.pending_list : state.pending ? [state.pending] : [])
                  .length > 0 ? (
                  <div className="space-y-3">
                    {(state.pending_list?.length
                      ? state.pending_list
                      : state.pending
                      ? [state.pending]
                      : []
                    ).map((item) => {
                      const replyVal = pcReplies[item.request_id] ?? "";
                      return (
                        <Card key={item.request_id} className="border-primary/50 shadow-md">
                          <CardHeader className="pb-3">
                            <div className="flex items-center justify-between">
                              <div className="flex items-center gap-2">
                                <Badge variant="warning">
                                  <Loader2 className="h-3 w-3 animate-spin" />
                                  等待手机飞书指令中 ({item.waiting_seconds}s)
                                </Badge>
                                <span className="font-mono text-xs text-muted-foreground">
                                  工作区：{item.workspace_name}
                                </span>
                                <Badge variant="outline">{item.kind}</Badge>
                              </div>
                              <Button
                                variant="outline"
                                size="sm"
                                onClick={async () => {
                                  const m = await bridgeApi.releasePending(item.request_id);
                                  notify(m);
                                  fetchState();
                                }}
                              >
                                释放回电脑端
                              </Button>
                            </div>
                            <CardTitle className="pt-1 text-sm">
                              当前正在等待确认（可在飞书卡片输入框填写计划，或在下方直接下发）
                            </CardTitle>
                          </CardHeader>
                          <CardContent className="space-y-3">
                            <div className="max-h-32 overflow-y-auto rounded-lg border bg-muted/40 p-3 text-xs leading-relaxed">
                              {item.summary || "AI 已完成当前步骤，等待下一步计划指令。"}
                            </div>
                            <div className="flex gap-2">
                              <Input
                                value={replyVal}
                                onChange={(e) =>
                                  setPcReplies((prev) => ({
                                    ...prev,
                                    [item.request_id]: e.target.value,
                                  }))
                                }
                                placeholder="在此输入下一步计划（留空点击右侧按钮即默认“批准并继续执行下一步”）..."
                              />
                              <Button
                                onClick={async () => {
                                  const text =
                                    replyVal.trim() ||
                                    "批准当前方案/结果，请继续执行下一步计划。";
                                  const m = await bridgeApi.resolvePendingWithText(
                                    text,
                                    item.request_id
                                  );
                                  setPcReplies((prev) => {
                                    const next = { ...prev };
                                    delete next[item.request_id];
                                    return next;
                                  });
                                  notify(m);
                                  fetchState();
                                }}
                              >
                                <Play className="h-3.5 w-3.5" />
                                批准并继续
                              </Button>
                            </div>
                          </CardContent>
                        </Card>
                      );
                    })}
                  </div>
                ) : (state.queued_list?.length ?? 0) > 0 || state.queued_instruction ? (
                  <Card className="border-emerald-500/30 bg-emerald-500/5">
                    <CardContent className="space-y-2.5 p-4">
                      <div className="flex items-center justify-between gap-4">
                        <div className="text-xs font-semibold text-emerald-600 dark:text-emerald-400">
                          📌 按工作区隔离的排队指令（对应工作区当前步骤一结束将自动下发）
                        </div>
                        <Button
                          variant="outline"
                          size="sm"
                          onClick={async () => {
                            await bridgeApi.clearQueuedInstruction();
                            notify("已清空全部排队指令");
                            fetchState();
                          }}
                        >
                          全部清空
                        </Button>
                      </div>
                      <div className="space-y-2">
                        {(state.queued_list?.length
                          ? state.queued_list
                          : state.queued_instruction
                          ? [{ workspace_name: "", instruction: state.queued_instruction }]
                          : []
                        ).map((q, idx) => (
                          <div
                            key={`${q.workspace_name || "any"}-${idx}`}
                            className="flex items-center justify-between gap-3 rounded-lg border bg-background/70 px-3 py-2 text-xs"
                          >
                            <div className="min-w-0 flex-1">
                              <Badge variant="outline" className="mr-2">
                                {q.workspace_name || "任意工作区"}
                              </Badge>
                              <span className="font-medium">「{q.instruction}」</span>
                            </div>
                            <Button
                              variant="ghost"
                              size="sm"
                              onClick={async () => {
                                await bridgeApi.clearQueuedInstruction(
                                  q.workspace_name || undefined
                                );
                                notify("已取消该排队指令");
                                fetchState();
                              }}
                            >
                              取消
                            </Button>
                          </div>
                        ))}
                      </div>
                    </CardContent>
                  </Card>
                ) : null}

                {/* Mode Switcher Cards */}
                <div>
                  <h2 className="mb-3 text-sm font-semibold">工作模式切换（同步联动右下角托盘菜单与飞书口令）</h2>
                  <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
                    {(["remote", "notify_only", "paused"] as WorkMode[]).map((m) => {
                      const active = state.mode === m;
                      const meta = MODE_META[m];
                      return (
                        <button
                          key={m}
                          onClick={() => handleModeChange(m)}
                          className={cn(
                            "flex flex-col items-start rounded-xl border p-4 text-left transition-all",
                            active
                              ? "border-primary bg-primary/[0.04] ring-1 ring-primary"
                              : "bg-card hover:bg-accent/40"
                          )}
                        >
                          <div className="flex w-full items-center justify-between">
                            <span className="flex items-center gap-2 text-sm font-semibold">
                              {meta.icon}
                              {meta.title}
                            </span>
                            <Badge variant={active ? "default" : "secondary"}>{meta.badge}</Badge>
                          </div>
                          <p className="mt-2 text-xs leading-relaxed text-muted-foreground">
                            {meta.desc}
                          </p>
                        </button>
                      );
                    })}
                  </div>
                </div>

                {/* Recent Sync History Table */}
                <Card>
                  <CardHeader className="pb-3">
                    <CardTitle className="text-sm">最近联动记录</CardTitle>
                    <CardDescription>
                      记录电脑端钩子触发与安卓飞书端审批/回复结果
                    </CardDescription>
                  </CardHeader>
                  <CardContent>
                    {state.history.length === 0 ? (
                      <div className="flex flex-col items-center justify-center rounded-lg border border-dashed py-10 text-center">
                        <Smartphone className="h-7 w-7 text-muted-foreground/50" />
                        <div className="mt-2 text-xs font-medium">暂无远程接力记录</div>
                        <p className="mt-1 max-w-sm text-[11px] text-muted-foreground">
                          当处于「远程值守」或「仅通知」模式且 Antigravity 完成当前步骤时，推送与回复记录会实时显示在这里。
                        </p>
                      </div>
                    ) : (
                      <div className="overflow-x-auto">
                        <table className="w-full text-left text-xs">
                          <thead>
                            <tr className="border-b text-muted-foreground">
                              <th className="pb-2.5 font-medium">工作区</th>
                              <th className="pb-2.5 font-medium">事件类型</th>
                              <th className="pb-2.5 font-medium">处理结果</th>
                              <th className="pb-2.5 font-medium">指令摘要</th>
                              <th className="pb-2.5 text-right font-medium">时间</th>
                            </tr>
                          </thead>
                          <tbody className="divide-y">
                            {state.history.map((row) => (
                              <tr key={row.id} className="hover:bg-muted/30">
                                <td className="py-2.5 pr-3 font-mono font-medium">
                                  {row.workspace}
                                </td>
                                <td className="py-2.5 pr-3">
                                  <Badge variant="outline">{row.event_kind}</Badge>
                                </td>
                                <td className="py-2.5 pr-3">
                                  <Badge
                                    variant={
                                      row.outcome.includes("继续") || row.outcome.includes("回答")
                                        ? "success"
                                        : "secondary"
                                    }
                                  >
                                    {row.outcome}
                                  </Badge>
                                </td>
                                <td className="max-w-xs truncate py-2.5 pr-3 text-muted-foreground">
                                  {row.detail}
                                </td>
                                <td className="py-2.5 text-right font-mono text-muted-foreground tabular-nums">
                                  {row.timestamp}
                                </td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>
                    )}
                  </CardContent>
                </Card>
              </>
            )}

            {/* ================= PAGE 2: LOGS ================= */}
            {page === "logs" && state && (
              <Card>
                <CardHeader className="pb-3">
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <div className="flex items-center gap-1.5">
                      {(
                        [
                          ["all", "全部日志"],
                          ["feishu", "飞书长连接"],
                          ["hook", "钩子事件"],
                          ["error", "警告与错误"],
                        ] as const
                      ).map(([key, label]) => (
                        <Button
                          key={key}
                          size="sm"
                          variant={logFilter === key ? "default" : "outline"}
                          onClick={() => setLogFilter(key)}
                        >
                          {label}
                        </Button>
                      ))}
                    </div>
                    <div className="flex items-center gap-2">
                      <Input
                        value={logQuery}
                        onChange={(e) => setLogQuery(e.target.value)}
                        placeholder="过滤日志关键字..."
                        className="h-8 w-48 text-xs"
                      />
                      <Button
                        variant="outline"
                        size="sm"
                        onClick={async () => {
                          await bridgeApi.clearLogs();
                          fetchState();
                        }}
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                        清空
                      </Button>
                    </div>
                  </div>
                </CardHeader>
                <CardContent>
                  {filteredLogs.length === 0 ? (
                    <div className="rounded-lg border border-dashed py-12 text-center text-xs text-muted-foreground">
                      暂无符合筛选条件的日志记录
                    </div>
                  ) : (
                    <div className="max-h-[480px] space-y-1.5 overflow-y-auto rounded-lg border bg-muted/30 p-3 font-mono text-xs">
                      {filteredLogs.map((entry) => (
                        <div
                          key={entry.id}
                          className="flex items-start gap-2.5 rounded px-2 py-1 hover:bg-muted/60"
                        >
                          <span className="shrink-0 text-muted-foreground tabular-nums">
                            {entry.timestamp}
                          </span>
                          <Badge
                            variant={
                              entry.level === "ERROR"
                                ? "destructive"
                                : entry.level === "WARN"
                                ? "warning"
                                : "secondary"
                            }
                            className="shrink-0 px-1.5 py-0 text-[10px]"
                          >
                            {entry.level}
                          </Badge>
                          <span className="shrink-0 text-muted-foreground">
                            [{entry.category}]
                          </span>
                          <span className="break-all">{entry.message}</span>
                        </div>
                      ))}
                    </div>
                  )}
                </CardContent>
              </Card>
            )}

            {/* ================= PAGE 3: FEISHU CONFIG ================= */}
            {page === "feishu" && (
              <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
                <Card className="lg:col-span-7">
                  <CardHeader>
                    <CardTitle className="text-sm">飞书企业自建应用凭证</CardTitle>
                    <CardDescription>
                      保存后客户端将立即自动重连飞书官方长连接通道，无需重启软件
                    </CardDescription>
                  </CardHeader>
                  <CardContent className="space-y-4">
                    <div className="space-y-1.5">
                      <label className="text-xs font-medium">App ID</label>
                      <Input
                        value={formCfg.feishu_app_id}
                        onChange={(e) => {
                          setFormCfg({ ...formCfg, feishu_app_id: e.target.value.trim() });
                          setFormDirty(true);
                        }}
                        placeholder="cli_xxxxxxxxxxxxxxxx"
                        className="font-mono"
                      />
                    </div>

                    <div className="space-y-1.5">
                      <div className="flex items-center justify-between">
                        <label className="text-xs font-medium">App Secret</label>
                        {state?.has_feishu_app_secret && (
                          <span className="text-[11px] text-emerald-500">
                            已加密脱敏保护（留空保存将保持原密钥不变）
                          </span>
                        )}
                      </div>
                      <div className="relative flex items-center">
                        <Input
                          type={showSecret ? "text" : "password"}
                          value={formCfg.feishu_app_secret}
                          onChange={(e) => {
                            setFormCfg({ ...formCfg, feishu_app_secret: e.target.value.trim() });
                            setFormDirty(true);
                          }}
                          placeholder={
                            state?.has_feishu_app_secret
                              ? "已保存 App Secret（留空不变，输入新值可覆盖）"
                              : "输入飞书应用的 App Secret"
                          }
                          className="pr-9 font-mono"
                        />
                        <button
                          type="button"
                          title={showSecret ? "隐藏密钥" : "显示密钥"}
                          aria-label="显示或隐藏密钥"
                          onClick={() => setShowSecret((s) => !s)}
                          className="absolute right-2.5 text-muted-foreground hover:text-foreground"
                        >
                          {showSecret ? (
                            <EyeOff className="h-4 w-4" />
                          ) : (
                            <Eye className="h-4 w-4" />
                          )}
                        </button>
                      </div>
                    </div>

                    <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
                      <div className="space-y-1.5">
                        <label className="text-xs font-medium">首次绑定配对码（可选）</label>
                        <Input
                          value={formCfg.pairing_code}
                          onChange={(e) => {
                            setFormCfg({ ...formCfg, pairing_code: e.target.value.trim() });
                            setFormDirty(true);
                          }}
                          placeholder="留空则首个发消息的账号自动绑定"
                        />
                      </div>

                      <div className="space-y-1.5">
                        <label className="text-xs font-medium">单步最长等待秒数</label>
                        <Input
                          type="number"
                          min={30}
                          max={7200}
                          value={formCfg.wait_timeout_sec}
                          onChange={(e) => {
                            setFormCfg({
                              ...formCfg,
                              wait_timeout_sec: Number(e.target.value) || 1800,
                            });
                            setFormDirty(true);
                          }}
                        />
                      </div>

                      <div className="space-y-1.5">
                        <label className="text-xs font-medium">手机续接新会话模型</label>
                        <select
                          aria-label="手机续接新会话模型"
                          value={formCfg.continuation_model || "pro"}
                          onChange={(e) => {
                            setFormCfg({
                              ...formCfg,
                              continuation_model: e.target.value,
                            });
                            setFormDirty(true);
                          }}
                          className="flex h-9 w-full rounded-md border border-input bg-background px-3 py-1 text-sm shadow-xs transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
                        >
                          <option value="pro">Pro（推荐，复杂代码任务）</option>
                          <option value="flash">Flash（更快更轻量）</option>
                          <option value="flash_lite">Flash Lite（极速简单任务）</option>
                          <option value="follow">跟随原会话模型</option>
                        </select>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center justify-between gap-3 border-t pt-4">
                      <div className="flex items-center gap-2">
                        <Button onClick={() => handleSaveConfig()} disabled={saving}>
                          {saving ? (
                            <Loader2 className="h-4 w-4 animate-spin" />
                          ) : (
                            <Save className="h-4 w-4" />
                          )}
                          保存并连接飞书长连接
                        </Button>
                        <Button variant="outline" onClick={handleSendTest}>
                          <Send className="h-3.5 w-3.5" />
                          发测试卡片
                        </Button>
                      </div>

                      {state?.bound_chat_id && (
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={async () => {
                            const m = await bridgeApi.unbindFeishuUser();
                            notify(m);
                            fetchState();
                          }}
                        >
                          <Unlink className="h-3.5 w-3.5" />
                          解除当前手机绑定
                        </Button>
                      )}
                    </div>
                  </CardContent>
                </Card>

                {/* Built-in Feishu Setup Quick Copy Checklist */}
                <Card className="lg:col-span-5">
                  <CardHeader>
                    <CardTitle className="text-sm">飞书后台配置速查（点击一键复制名称）</CardTitle>
                    <CardDescription>
                      在 open.feishu.cn 创建企业自建应用后按顺序完成：
                    </CardDescription>
                  </CardHeader>
                  <CardContent className="space-y-3 text-xs">
                    <div className="rounded-lg border p-3">
                      <div className="font-semibold">1. 添加能力 & 开通 4 个消息与图片权限</div>
                      <p className="mt-1 text-muted-foreground">
                        添加「机器人」能力，并在「权限管理」搜索开通（含手机发截图给 AI 所需的 `im:resource`）：
                      </p>
                      <div className="mt-2 flex flex-wrap gap-1.5">
                        {[
                          "im:message",
                          "im:message.p2p_msg:readonly",
                          "im:message:send_as_bot",
                          "im:resource",
                        ].map((perm) => (
                          <button
                            key={perm}
                            onClick={() => copySnippet(perm)}
                            className="inline-flex items-center gap-1 rounded border bg-muted/60 px-2 py-1 font-mono text-[11px] hover:bg-accent"
                          >
                            {copiedToken === perm ? (
                              <Check className="h-3 w-3 text-emerald-500" />
                            ) : (
                              <Copy className="h-3 w-3 text-muted-foreground" />
                            )}
                            {perm}
                          </button>
                        ))}
                      </div>
                    </div>

                    <div className="rounded-lg border p-3">
                      <div className="font-semibold">
                        2. 先在左侧填入凭证点「保存并连接」
                      </div>
                      <p className="mt-1 text-muted-foreground">
                        飞书后台保存长连接前会校验客户端在线，请先在左侧点保存看到「长连接在线」后再操作下一步。
                      </p>
                    </div>

                    <div className="rounded-lg border p-3">
                      <div className="font-semibold">3. 开启长连接事件与卡片回调</div>
                      <p className="mt-1 text-muted-foreground">
                        在「事件与回调」两个标签页均选**使用长连接**，分别添加：
                      </p>
                      <div className="mt-2 flex flex-wrap gap-1.5">
                        {["im.message.receive_v1", "card.action.trigger"].map((ev) => (
                          <button
                            key={ev}
                            onClick={() => copySnippet(ev)}
                            className="inline-flex items-center gap-1 rounded border bg-muted/60 px-2 py-1 font-mono text-[11px] hover:bg-accent"
                          >
                            {copiedToken === ev ? (
                              <Check className="h-3 w-3 text-emerald-500" />
                            ) : (
                              <Copy className="h-3 w-3 text-muted-foreground" />
                            )}
                            {ev}
                          </button>
                        ))}
                      </div>
                    </div>

                    <div className="rounded-lg border p-3">
                      <div className="font-semibold">4. 发布版本 & 安卓飞书发消息绑定</div>
                      <p className="mt-1 text-muted-foreground">
                        点击「版本管理与发布」创建版本发布后，在安卓飞书搜机器人发一句“你好”即自动完成绑定！
                      </p>
                    </div>
                  </CardContent>
                </Card>
              </div>
            )}

            {/* ================= PAGE 4: SYSTEM & HOOKS ================= */}
            {page === "system" && state && (
              <div className="space-y-5">
                <Card>
                  <CardHeader>
                    <CardTitle className="text-sm">Windows 桌面客户端与值守策略</CardTitle>
                    <CardDescription>
                      针对人离开电脑后的锁屏保活、系统托盘常驻及远程命令安全审批设置
                    </CardDescription>
                  </CardHeader>
                  <CardContent className="divide-y">
                    <div className="flex items-center justify-between py-3.5 first:pt-0">
                      <div className="pr-4">
                        <div className="text-sm font-medium">值守时防止 Windows 自动睡眠断网</div>
                        <p className="mt-0.5 text-xs text-muted-foreground">
                          开启后允许正常锁屏（Win+L）与关闭显示器，但阻止系统进入休眠导致 AI 与飞书断联
                        </p>
                      </div>
                      <Switch
                        aria-label="防止系统睡眠"
                        checked={state.config.prevent_sleep}
                        onCheckedChange={(v) => handleSystemSwitch({ prevent_sleep: v })}
                      />
                    </div>

                    <div className="flex items-center justify-between py-3.5">
                      <div className="pr-4">
                        <div className="text-sm font-medium">点击窗口关闭按钮（×）时最小化到右下角系统托盘</div>
                        <p className="mt-0.5 text-xs text-muted-foreground">
                          保持后台静默运行，可通过右下角托盘图标双击唤出或右键快捷切换模式
                        </p>
                      </div>
                      <Switch
                        aria-label="关闭窗口最小化到托盘"
                        checked={state.config.close_to_tray}
                        onCheckedChange={(v) => handleSystemSwitch({ close_to_tray: v })}
                      />
                    </div>

                    <div className="flex items-center justify-between py-3.5">
                      <div className="pr-4">
                        <div className="text-sm font-medium">开机自动启动并静默缩入托盘</div>
                        <p className="mt-0.5 text-xs text-muted-foreground">
                          写入当前用户注册表启动项，无需管理员权限
                        </p>
                      </div>
                      <Switch
                        aria-label="开机自动启动"
                        checked={state.config.auto_start}
                        onCheckedChange={(v) => handleSystemSwitch({ auto_start: v })}
                      />
                    </div>

                    <div className="flex items-center justify-between py-3.5 last:pb-0">
                      <div className="pr-4">
                        <div className="text-sm font-medium">终端命令（run_command）手机远程审批</div>
                        <p className="mt-0.5 text-xs text-muted-foreground">
                          开启后，远程值守模式下 AI 每次执行终端命令前都会先发飞书卡片等待你点「允许执行」
                        </p>
                      </div>
                      <Switch
                        aria-label="终端命令远程审批"
                        checked={state.config.command_guard}
                        onCheckedChange={(v) => handleSystemSwitch({ command_guard: v })}
                      />
                    </div>
                  </CardContent>
                </Card>

                <Card>
                  <CardHeader>
                    <div className="flex items-center justify-between">
                      <div>
                        <CardTitle className="text-sm">Antigravity 原生钩子插件集成</CardTitle>
                        <CardDescription>
                          使用纯 Rust 编译的毫秒级原生钩子程序连接 Antigravity 所有工作区
                        </CardDescription>
                      </div>
                      <Badge variant={state.plugin_installed ? "success" : "warning"}>
                        <CheckCircle2 className="h-3 w-3" />
                        {state.plugin_installed ? "已激活" : "未安装"}
                      </Badge>
                    </div>
                  </CardHeader>
                  <CardContent className="space-y-3 text-xs">
                    <div className="rounded-lg border bg-muted/40 p-3 font-mono text-[11px] leading-relaxed">
                      <div>插件目录：{state.plugin_path}</div>
                      <div className="mt-1">原生钩子：{state.hook_exe_path}</div>
                    </div>
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={async () => {
                        const m = await bridgeApi.reinstallPlugin();
                        notify(m);
                        fetchState();
                      }}
                    >
                      <PlugZap className="h-3.5 w-3.5" />
                      一键安装 / 修复 Antigravity 全局钩子插件
                    </Button>
                  </CardContent>
                </Card>

                <Card>
                  <CardHeader>
                    <div className="flex flex-wrap items-center justify-between gap-3">
                      <div>
                        <CardTitle className="text-sm">
                          软件版本与在线自动更新（jygyt_web 更新平台）
                        </CardTitle>
                        <CardDescription>
                          支持 ETag 省流检查、Range 断点续传、防降级重定向与强制 SHA-256 校验（支持 .zip 静默自替换与 .exe/.msi 安装器）
                        </CardDescription>
                      </div>
                      <div className="flex items-center gap-2">
                        <Badge variant="outline" className="font-mono">
                          v{state.app_version || "1.0.0"} (build {state.app_version_code || 10000})
                        </Badge>
                        <Button
                          variant="outline"
                          size="sm"
                          disabled={
                            checkingUpdate ||
                            updateState?.status === "downloading" ||
                            updateState?.status === "verifying"
                          }
                          onClick={handleCheckUpdate}
                        >
                          {checkingUpdate ? (
                            <Loader2 className="h-3.5 w-3.5 animate-spin" />
                          ) : (
                            <RefreshCw className="h-3.5 w-3.5" />
                          )}
                          检查更新
                        </Button>
                      </div>
                    </div>
                  </CardHeader>
                  <CardContent className="space-y-4">
                    <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
                      <div className="space-y-1.5 sm:col-span-2">
                        <label className="text-xs font-medium">更新平台地址（jygyt_web 域名）</label>
                        <Input
                          value={formCfg.update_base_url}
                          onChange={(e) => {
                            setFormCfg({ ...formCfg, update_base_url: e.target.value.trim() });
                            setFormDirty(true);
                          }}
                          placeholder="https://your-jygyt-domain.example.com"
                          className="font-mono text-xs"
                        />
                      </div>

                      <div className="space-y-1.5">
                        <label className="text-xs font-medium">软件标识（slug）</label>
                        <Input
                          value={formCfg.update_app_slug}
                          onChange={(e) => {
                            setFormCfg({ ...formCfg, update_app_slug: e.target.value.trim() });
                            setFormDirty(true);
                          }}
                          placeholder="feishu-sync-admin"
                          className="font-mono text-xs"
                        />
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center justify-between gap-4 border-t pt-3">
                      <div className="flex flex-wrap items-center gap-4">
                        <div className="flex items-center gap-2">
                          <span className="text-xs font-medium">更新通道：</span>
                          <select
                            aria-label="更新通道"
                            value={formCfg.update_channel || "stable"}
                            onChange={(e) => {
                              setFormCfg({ ...formCfg, update_channel: e.target.value });
                              setFormDirty(true);
                            }}
                            className="flex h-8 rounded-md border border-input bg-background px-2.5 text-xs shadow-xs"
                          >
                            <option value="stable">Stable（正式版）</option>
                            <option value="beta">Beta（内测通道）</option>
                          </select>
                        </div>

                        <div className="flex items-center gap-2">
                          <Switch
                            aria-label="启动时自动检查更新"
                            checked={formCfg.auto_check_update}
                            onCheckedChange={(v) => {
                              setFormCfg({ ...formCfg, auto_check_update: v });
                              setFormDirty(true);
                            }}
                          />
                          <span className="text-xs text-muted-foreground">启动时自动检查更新</span>
                        </div>
                      </div>

                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={saving}
                        onClick={() => handleSaveConfig()}
                      >
                        <Save className="h-3.5 w-3.5" />
                        保存更新设置
                      </Button>
                    </div>

                    {updateState && updateState.status !== "idle" && (
                      <div className="space-y-3 rounded-lg border bg-muted/30 p-3.5 text-xs">
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <div className="flex items-center gap-2 font-medium">
                            <span>{updateState.message}</span>
                            {updateState.release?.forceUpdate && (
                              <Badge variant="destructive">强制更新</Badge>
                            )}
                          </div>
                          {updateState.release?.latestVersion && (
                            <span className="font-mono text-[11px] text-muted-foreground">
                              目标版本 v{updateState.release.latestVersion} (build{" "}
                              {updateState.release.versionCode})
                            </span>
                          )}
                        </div>

                        {updateState.release?.changelog && (
                          <div className="max-h-28 overflow-y-auto whitespace-pre-wrap rounded border bg-background/70 p-2.5 text-[11px] leading-relaxed text-muted-foreground">
                            {updateState.release.changelog}
                          </div>
                        )}

                        {updateState.release?.sha256 && (
                          <div className="truncate font-mono text-[10px] text-muted-foreground">
                            SHA-256: {updateState.release.sha256}
                          </div>
                        )}

                        {(updateState.status === "downloading" ||
                          updateState.status === "verifying") && (
                          <div className="space-y-1.5">
                            <div className="h-2 w-full overflow-hidden rounded-full bg-muted">
                              <div
                                className="h-full bg-primary transition-all duration-200"
                                style={{ width: `${Math.min(100, Math.max(4, updateState.percent))}%` }}
                              />
                            </div>
                            <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                              <span>{updateState.percent.toFixed(1)}%</span>
                              <Button
                                size="sm"
                                variant="ghost"
                                onClick={() => bridgeApi.cancelUpdateDownload()}
                              >
                                取消下载
                              </Button>
                            </div>
                          </div>
                        )}

                        <div className="flex flex-wrap items-center gap-2">
                          {(updateState.status === "available" || updateState.status === "error") &&
                            updateState.release?.hasUpdate && (
                              <Button size="sm" onClick={handleDownloadUpdate}>
                                <Download className="h-3.5 w-3.5" />
                                下载并校验更新包
                              </Button>
                            )}
                          {updateState.status === "ready" && (
                            <Button size="sm" onClick={handleInstallUpdate}>
                              <Play className="h-3.5 w-3.5" />
                              立即安装并重启
                            </Button>
                          )}
                        </div>
                      </div>
                    )}
                  </CardContent>
                </Card>
              </div>
            )}
          </div>
        </main>
      </div>

      {/* Global Command Palette (Ctrl+K) */}
      <CommandPalette open={cmdOpen} onClose={() => setCmdOpen(false)} items={commandItems} />

      {/* Shadcn Bottom-Right Toast */}
      {toast && (
        <div
          className={cn(
            "fixed bottom-5 right-5 z-50 flex items-center gap-2 rounded-lg border px-4 py-2.5 text-xs font-medium shadow-lg transition-all",
            toast.kind === "err"
              ? "border-destructive/40 bg-destructive text-destructive-foreground"
              : "border-border bg-card text-card-foreground"
          )}
        >
          {toast.kind === "err" ? (
            <AlertCircle className="h-4 w-4 shrink-0" />
          ) : (
            <CheckCircle2 className="h-4 w-4 shrink-0 text-emerald-500" />
          )}
          <span>{toast.text}</span>
        </div>
      )}
    </div>
  );
}
