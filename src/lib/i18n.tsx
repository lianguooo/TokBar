import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useState,
  type ReactNode,
} from "react";

export type Lang = "zh" | "en";

const en = {
  // App shell
  "app.subtitle": "AI Usage Dashboard",
  "nav.overview": "Overview",
  "nav.trends": "Trends",
  "nav.sessions": "Sessions",
  "nav.models": "Models",
  "nav.blocks": "Activity Windows",
  "nav.settings": "Settings",
  "app.refresh": "Refresh",
  "app.scanning": "Scanning…",
  "app.scanProgress": "Scanning {done}/{total}",
  "app.upToDate": "Up to date",
  "app.refreshed": "Updated {n} entries",
  "update.available": "New version {v} available",
  "update.action": "Update & Restart",
  "update.later": "Later",
  "update.downloading": "Downloading… {pct}%",
  "update.installing": "Installing…",
  "update.check": "Check for updates",
  "update.checking": "Checking…",
  "update.upToDate": "TokBar is up to date.",
  "update.checkFailed": "Couldn't check for updates: {error}",
  "update.installFailed": "Couldn't install the update: {error}",
  "update.currentVersion": "Current version {v}",
  "update.automatic": "TokBar checks automatically while it stays running.",
  "update.desktopOnly": "Update checks are available in the desktop app.",
  "range.today": "Today",
  "range.7d": "7D",
  "range.30d": "30D",
  "range.90d": "90D",
  "range.all": "All",

  // Overview
  "billing.title": "Reference amounts are not subscription spending",
  "billing.calculate": "Amounts estimate equivalent API token costs. Token counts come from local logs; these dollars do not measure subscription credits or remaining limits.",
  "billing.auto": "Amounts prefer reported log costs and otherwise use API estimates. This mixed total is not a verified bill or subscription usage.",
  "billing.display": "Amounts come only from logs. Missing amounts count as zero, which does not establish actual cost or remaining subscription usage.",
  "billing.subscription": "Subscription usage and official limits",
  "billing.subscriptionHint": "Subscription Fast rates may differ from API rates. Do not infer credit consumption or long-context surcharges from these dollars. Check the official account usage page; saved-account quota snapshots are also available under Advanced. Other subscriptions must be checked with their provider.",
  "billing.officialUsage": "Open Codex usage dashboard",
  "billing.officialRules": "Official subscription pricing",
  "billing.openFailed": "Could not open the browser. Visit chatgpt.com/codex/settings/usage or use /status in Codex CLI.",
  "billing.quickHint": "API estimate · not subscription spending",
  "codexProbe.source": "Official general-limit snapshot · not calculated from tokens or API prices",
  "codexProbe.noQuota": "Quota has not been retrieved. Refresh quota to query the official account; no message is sent.",
  "codexProbe.previous": "Showing the last successful snapshot; the current quota is unavailable.",
  "codexProbe.otherWindow": "Other window remaining: {n}%",
  "codexProbe.secondaryReset": "Other window resets: {time}",
  "codexProbe.expired": "A reported reset time has passed. Refresh before relying on these percentages.",
  "overview.totalCost": "Reference Cost",
  "overview.totalTokens": "Total Tokens",
  "overview.requests": "Requests",
  "overview.sessions": "Sessions",
  "overview.activeDays": "{n} active days",
  "overview.inOut": "in {in} / out {out}",
  "overview.cacheRead": "cache read {n}",
  "overview.agents": "{n} agents",
  "overview.costTrend": "Reference Cost Trend",
  "overview.costByModel": "Reference Cost by Model",
  "overview.costByAgent": "Reference Cost by Agent",
  "overview.topProjects": "Top Projects",
  "overview.projectStats": "{cost} · {tokens} tok · {sessions} sessions",
  "common.empty": "No usage data in this period",
  "common.loadFailed": "Failed to load data",
  "common.retry": "Retry",
  "blocks.remainHM": "{h}h {m}m left",
  "blocks.remainM": "{m}m left",
  "unit.perMin": "/min",
  "unit.perHour": "/h",
  "unit.tok": "tok",

  // Table heads
  "th.date": "Date",
  "th.time": "Time",
  "th.input": "Input",
  "th.output": "Output",
  "th.cacheWrite": "Cache Write",
  "th.cacheRead": "Cache Read",
  "th.requests": "Requests",
  "th.cost": "Ref. Cost",
  "th.project": "Project",
  "th.agent": "Agent",
  "th.models": "Models",
  "th.lastActivity": "Last Activity",
  "th.tokens": "Tokens",
  "th.model": "Model",

  // Trends
  "trends.byDay": "Daily",
  "trends.byWeek": "Weekly",
  "trends.byMonth": "Monthly",
  "trends.dailyCost": "Daily Reference Cost",
  "trends.dailyTokens": "Daily Tokens by Type",
  "trends.dailyBreakdown": "Daily Breakdown",
  "chart.input": "Input",
  "chart.output": "Output",
  "chart.cacheRead": "Cache Read",
  "chart.cacheWrite": "Cache Write",

  // Sessions
  "sessions.title": "Sessions",
  "sessions.empty": "No sessions in this period",
  "sessions.search": "Search project / session / model…",
  "sessions.allAgents": "All",
  "sessions.retentionHint":
    "Session details are kept for 30 days. Older token and cost history remains available in Trends.",

  // Models
  "models.costDist": "Reference Cost Distribution",
  "models.tokenDist": "Token Distribution",
  "models.all": "All Models",

  // Blocks
  "blocks.desc":
    "Local activity grouped into 5-hour windows over the last 14 days. These are not official subscription billing windows or quota reset times.",
  "blocks.empty": "No activity windows in the last 14 days",
  "blocks.active": "Active block",
  "blocks.completed": "Completed",
  "blocks.live": "LIVE",
  "blocks.cost": "Ref. Cost",
  "blocks.tokens": "Tokens",
  "blocks.requests": "Requests",
  "blocks.burnRate": "Burn rate",
  "blocks.costRate": "Reference cost rate",

  // Settings
  "settings.language": "Language",
  "settings.languageDesc": "Display language for the interface.",
  "settings.general": "General",
  "settings.softwareUpdate": "Software Update",
  "settings.autostart": "Launch at login",
  "settings.autostartDesc": "Start TokBar automatically when you log in.",
  "settings.appearance": "Appearance",
  "settings.themeMode": "Theme",
  "settings.theme.dark": "Dark",
  "settings.theme.light": "Light",
  "settings.accentColor": "Accent color",
  "settings.trayDisplay": "Menu Bar",
  "settings.trayDisplayDesc":
    "What to show next to the menu bar icon at the top right of your screen.",
  "settings.tray.cost": "Today’s API estimate",
  "settings.tray.tokens": "Today's tokens",
  "settings.tray.off": "Icon only",
  "settings.dataSources": "Data Sources",
  "settings.notDetected": "Not detected on this machine",
  "settings.sources.inactive": "Not detected ({n})",
  "settings.files": "{n} files",
  "settings.lastScan":
    "Last scan: {parsed} of {total} files re-parsed, {entries} entries updated in {ms} ms.",
  "settings.retention": "Data Retention",
  "settings.retentionDesc":
    "Remove Claude Code and Codex session logs whose last activity was over 30 days ago. Daily token and cost history is archived first.",
  "settings.retentionPolicy": "Full session details: 30 days",
  "settings.retentionPreview": "Preview cleanup",
  "settings.retentionPreviewing": "Checking…",
  "settings.retentionSummary": "{sessions} sessions · {files} files · {size}",
  "settings.retentionPreserve":
    "TokBar will preserve {tokens} tokens and {cost} in daily usage history.",
  "settings.retentionSkipped":
    "{n} older sessions use shared or unsupported sources and will be skipped.",
  "settings.retentionEmpty": "No supported sessions older than 30 days.",
  "settings.retentionDelete": "Delete old sessions",
  "settings.retentionConfirmTitle": "Delete original session logs?",
  "settings.retentionConfirmDesc":
    "The conversations will no longer be available in Claude Code or Codex. Token and cost history will remain in TokBar.",
  "settings.retentionCancel": "Cancel",
  "settings.retentionConfirm": "Delete permanently",
  "settings.retentionDeleting": "Archiving and deleting…",
  "settings.retentionSuccess":
    "Archived {sessions} sessions and deleted {files} source files.",
  "settings.retentionPending":
    "Usage was archived, but {n} changed or locked files could not be deleted.",
  "settings.retentionFailed": "Cleanup failed: {error}",
  "settings.costMode": "Amount Source",
  "settings.mode.auto": "Log + API fallback",
  "settings.mode.autoDesc":
    "Use the log amount when present, otherwise estimate at API rates. Neither is verified subscription spending.",
  "settings.mode.calculate": "API equivalent",
  "settings.mode.calculateDesc":
    "Estimate equivalent API token costs. Does not calculate subscription credits or remaining limits.",
  "settings.mode.display": "Log only",
  "settings.mode.displayDesc": "Only show amounts reported in logs. Missing amounts contribute zero; this does not mean the subscription was free.",
  "th.cachePercent": "Cache %",
  "sessions.cachePercentHint": "Cache-read tokens / total tokens",
  "pricing.pending": "{count} models awaiting pricing",
  "pricing.pendingHint": "Unpriced usage still counts toward tokens. Dismiss alerts here and restore them in Pricing Data.",
  "pricing.openSettings": "Pricing settings",
  "pricing.ignoreModel": "Ignore pricing alerts for {model}",
  "pricing.ignoreCurrent": "Dismiss alerts for all listed models",
  "pricing.ignored": "Ignored pricing alerts ({count})",
  "pricing.restore": "Restore",
  "pricing.restoreModel": "Restore pricing alerts for {model}",
  "pricing.restoreAll": "Restore all",
  "pricing.saveFailed": "Could not save pricing alerts. Please try again.",
  "pricing.incomplete": "Cost totals are incomplete: prices are unavailable for {models}. Update pricing in Settings; token counts are still recorded.",
  "settings.pricing": "Pricing Data",
  "settings.pricingDesc":
    "API estimates use LiteLLM token prices, not subscription credit rates. Prices refresh daily while TokBar is running. Background updates retry previously unpriced logs; manual updates reprice available logs. Archived amounts remain unchanged.",
  "settings.pricingRefresh": "Update pricing now",
  "settings.pricingRefreshing": "Updating…",
  "settings.pricingRefreshed":
    "Updated — {count} models; active usage re-priced, archived history unchanged.",
  "settings.pricingRefreshFailed": "Update failed: {error}",

  // Quick panel (menu bar popover)
  "quick.todayCost": "Today’s API Estimate",
  "quick.todayTokens": "Tokens Today",
  "quick.todayRequests": "Requests Today",
  "quick.monthCost": "Month · API Est.",
  "quick.activeBlock": "Local Activity Window",
  "quick.noActiveBlock": "No local activity window",
  "quick.burnRate": "Burn rate",
  "quick.costRate": "Reference cost rate",
  "quick.blockEnds": "Local window ends",
  "quick.openDashboard": "Open Dashboard",

  // Subscription reference comparison (Overview)
  "roi.title": "Subscription Comparison",
  "roi.subtitle": "This month · reference only",
  "roi.apiValue": "API-equivalent estimate",
  "roi.youPay": "configured monthly fees",
  "roi.multiple": "API estimate / configured fees: {x}×",
  "roi.noUsage": "no usage",
  "roi.untitled": "Untitled",
  "roi.hint":
    "Local logs do not identify the paying subscription seat. Covered agents are counted once; fees are entered manually. This comparison is not actual savings, a bill, or quota consumption.",

  // Settings — subscriptions
  "settings.subscriptions": "Subscriptions",
  "settings.subscriptionsDesc":
    "Enter monthly plan fees to compare against local API-equivalent estimates. Adding a plan does not connect its account or import billing data.",
  "settings.sub.namePlaceholder": "Plan name",
  "settings.sub.agent": "Covers",
  "settings.sub.pickAgents": "Pick agents",
  "settings.sub.addAgent": "Add",
  "settings.sub.perMonth": "/mo",
  "settings.sub.quickAdd": "Quick add",
  "settings.sub.custom": "Custom",
  "settings.sub.add": "Add subscription",
  "settings.sub.remove": "Remove",
  "settings.sub.confirmRemove": "Confirm delete",
  "settings.sub.empty":
    "Add a plan below to compare configured fees with API estimates on the Overview.",

  // Advanced (opt-in) features
  "settings.advanced": "Advanced",
  "settings.advancedDesc":
    "Off by default. These two write outside TokBar’s own data: one edits your Codex config and login, the other deletes source log files.",
  "settings.codexSwitch": "Codex account & provider switch",
  "settings.codexSwitchDesc":
    "Switch the Codex account and model provider from here. Edits $CODEX_HOME/config.toml and swaps auth.json.",
  "settings.antigravitySwitch": "Antigravity account switch",
  "clashfast.node": "ClashFast node",
  "clashfast.none": "None",
  "clashfast.search": "Search nodes…",
  "clashfast.refresh": "Refresh",
  "clashfast.unavailable": "ClashFast unavailable",
  "antigravitySwitch.saveCurrent": "Save current account",
  "antigravitySwitch.addAccount": "Add account",
  "antigravitySwitch.name": "Name",
  "antigravitySwitch.currentAccountName": "Current account name",
  "antigravitySwitch.pending": "{name} · waiting for sign-in",
  "antigravitySwitch.captured": "Account {name} saved",
  "antigravitySwitch.loadFailed": "Load failed",
  "settings.sessionDelete": "Delete individual sessions",
  "settings.sessionDeleteDesc":
    "Adds a delete action to the sessions table. Removes the session’s source log; daily totals are kept.",

  // Codex switch
  "codexSwitch.title": "Codex Account & Provider",
  "codexSwitch.home": "Codex home: {path}",
  "codexSwitch.restartHint": "Switching accounts closes Codex before changing credentials and proxy settings, then restarts it.",
  "codexSwitch.accounts": "Accounts",
  "codexProbe.auto": "Automatically send after 5h reset",
  "codexProbe.test": "Test · hi",
  "codexProbe.running": "Working…",
  "codexProbe.refresh": "Refresh quota",
  "codexProbe.hint": "gpt-5.6-luna · low. Auto sends hi 1 minute after reset; zero quota skips. Keep TokBar running; checks resume after wake.",
  "codexProbe.primary": "5h remaining: {n}%",
  "codexProbe.secondary": "Weekly remaining: {n}%",
  "codexProbe.reset": "5h resets: {time}",
  "codexProbe.checked": "Quota checked: {time}",
  "codexProbe.next": "Next check / test: {time}",
  "codexProbe.success": "hi sent successfully.",
  "codexProbe.skipped": "Skipped: quota exhausted or usage unavailable.",
  "codexProbe.ready": "Quota refreshed.",
  "codexProbe.interrupted": "Attempt recorded; completion unknown. No immediate automatic resend.",
  "codexProbe.attempted": "Last attempt: {time}",

  "codexSwitch.providers": "Providers",
  "codexSwitch.official": "Official ChatGPT",
  "codexSwitch.officialDesc": "Send requests straight to ChatGPT.",
  "codexSwitch.current": "Current",
  "codexSwitch.signedIn": "Signed in",
  "codexSwitch.signedInHint":
    "Still the signed-in account — selecting a provider only changes where requests go.",
  "codexSwitch.use": "Use",
  "codexSwitch.relaunch": "Restart",
  "codexSwitch.working": "Working…",
  "codexSwitch.edit": "Edit",
  "codexSwitch.delete": "Delete",
  "codexSwitch.confirmDelete": "Confirm delete",
  "codexSwitch.cancel": "Cancel",
  "codexSwitch.save": "Save",
  "codexSwitch.addProvider": "Add provider",
  "codexSwitch.addAccount": "Add account",
  "codexSwitch.import": "Import from CodexPlusPlus",
  "codexSwitch.importHint":
    "{n} account(s) found in CodexPlusPlus’s store. Importing copies their logins here; ones already saved are skipped.",
  "codexSwitch.saveCurrent": "Save current account",
  "codexSwitch.saveCurrentDesc":
    "A Codex login was found but is not saved yet. Name it so you can switch back to it later.",
  "codexSwitch.name": "Name",
  "codexSwitch.baseUrl": "Base URL",
  "codexSwitch.token": "Bearer token",
  "codexSwitch.model": "Model",
  "codexSwitch.modelHint": "Written to the top-level model in config.toml when selected.",
  "codexSwitch.currentAccountName": "Name for the account being signed out",
  "codexSwitch.addAccountWarning":
    "Adding an account signs the current one out: its auth.json is archived here, then removed. Sign in with the new account when Codex reopens to save it here.",
  "codexSwitch.pending": "{name} · waiting for sign-in",
  "codexSwitch.pendingHint":
    "Sign in to Codex as {name}. This panel adopts it automatically.",
  "codexSwitch.captured": "Account {name} was signed in and saved",
  "codexSwitch.noChange": "Already selected — nothing was changed.",
  "codexSwitch.empty": "No accounts or providers yet.",
  "codexSwitch.noCodex": "No Codex config found at this path.",
  "codexSwitch.loadFailed": "Could not read the Codex config",

  // Session delete
  "sessions.delete": "Delete",
  "sessions.deleteConfirm": "Delete log?",
  "sessions.deleteTitle": "Delete this session’s log file?",
  "sessions.deleteBody":
    "{size} on disk will be removed. Daily cost and token totals are kept; the conversation itself is gone for good.",
  "sessions.deleteShared":
    "Skipped: this log file also holds other sessions, so deleting it would take them too.",
  "sessions.deleteStale":
    "Skipped: the log file changed since the last scan. Refresh and try again.",
  "sessions.deleted": "Deleted — {size} freed",
  "sessions.deleteFailed": "Delete failed",
  // Delete button inside Codex itself
  "settings.codexInject": "Show the delete button inside Codex",
  "settings.codexInjectDesc":
    "Adds the same delete action to Codex’s own sidebar. Codex can only be scripted when it is started with a debug port, so turning this on quits a running Codex and reopens it once. After that TokBar never launches Codex on its own — quit it and it stays quit.",
  "settings.codexInjectPlatforms":
    "Supported on macOS and Windows. Microsoft Store installations are detected automatically.",
  "settings.codexInjectAttached": "Attached to Codex · port {port}",
  "settings.codexInjectWaiting": "Not attached to Codex",
  "settings.codexInjectNoAutoLaunch":
    "TokBar will not reopen Codex by itself. Start Codex from here when you want the delete button back.",
  "settings.codexInjectRelaunch": "Relaunch Codex",
  "settings.codexInjectApp": "Codex app",
  "settings.codexInjectAppPlaceholder": "Auto-detected; set a path to override",
  "settings.codexInjectConflict":
    "If CodexPlusPlus is installed, quit it first — both use debug port 9229 and would fight over the same Codex window.",

  // Advanced page
  "nav.advanced": "Advanced",
  "advanced.desc":
    "Everything here writes outside TokBar’s own data: two opt-in features that change your Codex config and login, and a sweep that deletes source logs.",
  "advanced.enable": "Enable",
  "advanced.retention": "Delete sessions older than 30 days",
};

const zh: Record<keyof typeof en, string> = {
  "app.subtitle": "AI 用量仪表盘",
  "nav.overview": "总览",
  "nav.trends": "趋势",
  "nav.sessions": "会话",
  "nav.models": "模型",
  "nav.blocks": "活动区间",
  "nav.settings": "设置",
  "app.refresh": "刷新",
  "app.scanning": "扫描中…",
  "app.scanProgress": "扫描中 {done}/{total}",
  "app.upToDate": "已是最新",
  "app.refreshed": "已更新 {n} 条",
  "update.available": "发现新版本 {v}",
  "update.action": "更新并重启",
  "update.later": "稍后",
  "update.downloading": "下载中… {pct}%",
  "update.installing": "安装中…",
  "update.check": "检查更新",
  "update.checking": "正在检查…",
  "update.upToDate": "TokBar 已是最新版本。",
  "update.checkFailed": "检查更新失败：{error}",
  "update.installFailed": "安装更新失败：{error}",
  "update.currentVersion": "当前版本 {v}",
  "update.automatic": "TokBar 会在运行期间自动检查新版本。",
  "update.desktopOnly": "仅桌面应用支持检查更新。",
  "range.today": "今日",
  "range.7d": "7天",
  "range.30d": "30天",
  "range.90d": "90天",
  "range.all": "全部",

  "billing.title": "参考金额不代表订阅实际消费",
  "billing.calculate": "金额按 API 单价估算等价费用；Token 来自本地日志。这些美元数不代表订阅积分消耗或剩余额度。",
  "billing.auto": "优先采用日志报告金额，缺失时使用 API 估算。混合汇总不代表已核验账单或订阅额度消耗。",
  "billing.display": "只汇总日志金额；缺失金额按零汇总，不能据此认定实际消费为零或判断订阅剩余额度。",
  "billing.subscription": "订阅用量与官方额度",
  "billing.subscriptionHint": "订阅 Fast 倍率可能与 API 不同，不能由这里的美元金额反推积分消耗或长上下文加价。请查看官方账号用量页；已保存账号也可在高级功能查询额度快照。其他订阅请以对应供应商为准。",
  "billing.officialUsage": "打开 Codex 官方用量页",
  "billing.officialRules": "官方订阅定价说明",
  "billing.openFailed": "无法打开浏览器。请访问 chatgpt.com/codex/settings/usage，或在 Codex CLI 使用 /status。",
  "billing.quickHint": "API 等价估算 · 非订阅消费",
  "codexProbe.source": "官方通用额度快照 · 不由 Token 或 API 金额反推",
  "codexProbe.noQuota": "尚未取得额度。点击“刷新额度”查询官方账号，不会发送消息。",
  "codexProbe.previous": "以下是上次成功查询的快照，当前额度暂不可用。",
  "codexProbe.otherWindow": "其他窗口剩余：{n}%",
  "codexProbe.secondaryReset": "其他窗口重置：{time}",
  "codexProbe.expired": "已超过返回的重置时间，请刷新后再依据这些百分比判断额度。",
  "overview.totalCost": "参考费用",
  "overview.totalTokens": "总 Token",
  "overview.requests": "请求数",
  "overview.sessions": "会话数",
  "overview.activeDays": "{n} 个活跃天",
  "overview.inOut": "输入 {in} / 输出 {out}",
  "overview.cacheRead": "缓存读取 {n}",
  "overview.agents": "{n} 个 Agent",
  "overview.costTrend": "参考费用趋势",
  "overview.costByModel": "按模型分布",
  "overview.costByAgent": "按 Agent 分布",
  "overview.topProjects": "项目排行",
  "overview.projectStats": "{cost} · {tokens} tok · {sessions} 个会话",
  "common.empty": "该时间段内暂无使用数据",
  "common.loadFailed": "数据加载失败",
  "common.retry": "重试",
  "blocks.remainHM": "还剩 {h} 小时 {m} 分",
  "blocks.remainM": "还剩 {m} 分钟",
  "unit.perMin": "/分钟",
  "unit.perHour": "/小时",
  "unit.tok": "tok",

  "th.date": "日期",
  "th.time": "时间段",
  "th.input": "输入",
  "th.output": "输出",
  "th.cacheWrite": "缓存写入",
  "th.cacheRead": "缓存读取",
  "th.requests": "请求数",
  "th.cost": "参考费用",
  "th.project": "项目",
  "th.agent": "Agent",
  "th.models": "模型",
  "th.lastActivity": "最近活动",
  "th.tokens": "Token",
  "th.model": "模型",

  "trends.byDay": "按日",
  "trends.byWeek": "按周",
  "trends.byMonth": "按月",
  "trends.dailyCost": "每日参考费用",
  "trends.dailyTokens": "每日 Token(按类型)",
  "trends.dailyBreakdown": "每日明细",
  "chart.input": "输入",
  "chart.output": "输出",
  "chart.cacheRead": "缓存读取",
  "chart.cacheWrite": "缓存写入",

  "sessions.title": "会话",
  "sessions.empty": "该时间段内暂无会话",
  "sessions.search": "搜索项目 / 会话 / 模型…",
  "sessions.allAgents": "全部",
  "sessions.retentionHint":
    "会话详情保留 30 天；更早的 Token 与金额历史仍可在趋势页查看。",

  "models.costDist": "参考费用分布",
  "models.tokenDist": "Token 分布",
  "models.all": "全部模型",

  "blocks.desc": "按本地日志划分的 5 小时活动区间，显示最近 14 天；不代表官方订阅账期或额度重置时间。",
  "blocks.empty": "最近 14 天没有活动区间",
  "blocks.active": "进行中",
  "blocks.completed": "已结束",
  "blocks.live": "进行中",
  "blocks.cost": "参考费用",
  "blocks.tokens": "Token",
  "blocks.requests": "请求数",
  "blocks.burnRate": "燃烧率",
  "blocks.costRate": "参考费用速率",

  "settings.language": "语言",
  "settings.languageDesc": "界面显示语言。",
  "settings.general": "通用",
  "settings.softwareUpdate": "软件更新",
  "settings.autostart": "开机自启",
  "settings.autostartDesc": "登录系统时自动启动 TokBar。",
  "settings.appearance": "外观",
  "settings.themeMode": "主题",
  "settings.theme.dark": "深色",
  "settings.theme.light": "浅色",
  "settings.accentColor": "主题色",
  "settings.trayDisplay": "菜单栏",
  "settings.trayDisplayDesc": "屏幕右上角菜单栏图标旁显示的内容。",
  "settings.tray.cost": "今日 API 估算",
  "settings.tray.tokens": "今日 Token",
  "settings.tray.off": "仅图标",
  "settings.dataSources": "数据源",
  "settings.notDetected": "本机未检测到",
  "settings.sources.inactive": "未检测到 ({n})",
  "settings.files": "{n} 个文件",
  "settings.lastScan":
    "上次扫描:重新解析 {parsed}/{total} 个文件,更新 {entries} 条记录,耗时 {ms} 毫秒。",
  "settings.retention": "数据保留",
  "settings.retentionDesc":
    "删除最后活动时间超过 30 天的 Claude Code 和 Codex 会话日志，删除前会先归档每日 Token 与金额。",
  "settings.retentionPolicy": "完整会话详情：保留 30 天",
  "settings.retentionPreview": "预览可清理内容",
  "settings.retentionPreviewing": "正在检查…",
  "settings.retentionSummary": "{sessions} 个会话 · {files} 个文件 · {size}",
  "settings.retentionPreserve":
    "TokBar 将在每日用量历史中保留 {tokens} Token 和 {cost}。",
  "settings.retentionSkipped":
    "另有 {n} 个旧会话来自共享或暂不支持的数据源，本次会跳过。",
  "settings.retentionEmpty": "当前没有超过 30 天且支持清理的会话。",
  "settings.retentionDelete": "删除旧会话",
  "settings.retentionConfirmTitle": "确定删除原始会话日志？",
  "settings.retentionConfirmDesc":
    "删除后将无法在 Claude Code 或 Codex 中查看这些对话，但 TokBar 会继续保留 Token 与金额历史。",
  "settings.retentionCancel": "取消",
  "settings.retentionConfirm": "永久删除",
  "settings.retentionDeleting": "正在归档并删除…",
  "settings.retentionSuccess": "已归档 {sessions} 个会话并删除 {files} 个源文件。",
  "settings.retentionPending":
    "用量已归档，但仍有 {n} 个已变化或被占用的文件无法删除。",
  "settings.retentionFailed": "清理失败：{error}",
  "settings.costMode": "金额来源",
  "settings.mode.auto": "日志优先",
  "settings.mode.autoDesc":
    "优先使用日志金额，缺失时按 API 价估算；不代表订阅实际支出。",
  "settings.mode.calculate": "API 等价估算",
  "settings.mode.calculateDesc": "按 Token 和 API 价格估算等价费用，不计算订阅积分或剩余额度。",
  "settings.mode.display": "仅日志金额",
  "settings.mode.displayDesc": "只汇总日志报告金额；缺失记为零不表示订阅使用免费。",
  "th.cachePercent": "缓存占比",
  "sessions.cachePercentHint": "缓存读取 Token ÷ 总 Token",
  "pricing.pending": "{count} 个模型待补价",
  "pricing.pendingHint": "缺价模型的 Token 已计入，API 估算暂不含这部分费用。忽略后可在设置的「定价数据」中恢复提示。",
  "pricing.openSettings": "前往定价设置",
  "pricing.ignoreModel": "忽略 {model} 的待补价提示",
  "pricing.ignoreCurrent": "关闭当前所有模型的待补价提示",
  "pricing.ignored": "已忽略的待补价提示（{count}）",
  "pricing.restore": "恢复",
  "pricing.restoreModel": "恢复 {model} 的待补价提示",
  "pricing.restoreAll": "全部恢复",
  "pricing.saveFailed": "待补价提示设置未保存，请重试。",
  "pricing.incomplete": "费用合计不完整：{models} 缺少价格。请在设置中更新价格；Token 用量仍正常记录。",
  "settings.pricing": "定价数据",
  "settings.pricingDesc":
    "API 估算采用 LiteLLM Token 价格，不是订阅积分价。TokBar 运行时每日更新；后台更新补算此前缺价日志，手动更新重算现存日志。已归档金额不变。",
  "settings.pricingRefresh": "立即更新价格",
  "settings.pricingRefreshing": "更新中…",
  "settings.pricingRefreshed":
    "已更新 —— 共 {count} 个模型；现存日志已重新计价，归档历史保持不变。",
  "settings.pricingRefreshFailed": "更新失败:{error}",

  "quick.todayCost": "今日 API 估算",
  "quick.todayTokens": "今日 Token",
  "quick.todayRequests": "今日请求",
  "quick.monthCost": "本月 API 估算",
  "quick.activeBlock": "本地活动区间",
  "quick.noActiveBlock": "暂无本地活动区间",
  "quick.burnRate": "燃烧率",
  "quick.costRate": "参考费用速率",
  "quick.blockEnds": "本地区间结束",
  "quick.openDashboard": "打开主面板",

  // 订阅费用对照(总览)
  "roi.title": "订阅费用对照",
  "roi.subtitle": "本月 · 仅供参考",
  "roi.apiValue": "API 等价费用估算",
  "roi.youPay": "配置的套餐月费",
  "roi.multiple": "API 估算 / 配置月费：{x}×",
  "roi.noUsage": "暂无用量",
  "roi.untitled": "未命名",
  "roi.hint":
    "本地日志无法确定用量属于哪个订阅账号。覆盖的 Agent 只计一次，月费由你填写。此对照不代表实际节省、账单或额度消耗。",

  // 设置 — 订阅
  "settings.subscriptions": "订阅",
  "settings.subscriptionsDesc":
    "填写套餐月费，与本地用量的 API 等价估算对照。添加套餐不会连接账号或导入实际账单。",
  "settings.sub.namePlaceholder": "套餐名称",
  "settings.sub.agent": "覆盖",
  "settings.sub.pickAgents": "选择 Agent",
  "settings.sub.addAgent": "添加",
  "settings.sub.perMonth": "/月",
  "settings.sub.quickAdd": "快速添加",
  "settings.sub.custom": "自定义",
  "settings.sub.add": "添加订阅",
  "settings.sub.remove": "删除",
  "settings.sub.confirmRemove": "确认删除",
  "settings.sub.empty": "在下方添加套餐，即可在总览对照配置月费与 API 估算。",

  // Advanced (opt-in) features
  "settings.advanced": "高级功能",
  "settings.advancedDesc":
    "默认关闭。这两项会写入 TokBar 自身数据以外的位置：一个修改 Codex 配置与登录，一个删除源日志文件。",
  "settings.codexSwitch": "Codex 账号与供应商切换",
  "settings.codexSwitchDesc":
    "在这里切换 Codex 账号和模型供应商。会修改 $CODEX_HOME/config.toml 并替换 auth.json。",
  "settings.antigravitySwitch": "Antigravity 账号切换",
  "clashfast.node": "ClashFast 节点",
  "clashfast.none": "不指定节点",
  "clashfast.search": "搜索节点…",
  "clashfast.refresh": "刷新",
  "clashfast.unavailable": "ClashFast 不可用",
  "antigravitySwitch.saveCurrent": "收录当前账号",
  "antigravitySwitch.addAccount": "添加账号",
  "antigravitySwitch.name": "名称",
  "antigravitySwitch.currentAccountName": "当前账号名称",
  "antigravitySwitch.pending": "{name} · 等待登录",
  "antigravitySwitch.captured": "账号 {name} 已收录",
  "antigravitySwitch.loadFailed": "读取失败",
  "settings.sessionDelete": "删除单条会话",
  "settings.sessionDeleteDesc":
    "在会话列表里增加删除操作。会删掉该会话的源日志，每日用量统计保留。",

  // Codex switch
  "codexSwitch.title": "Codex 账号与供应商",
  "codexSwitch.home": "Codex 目录：{path}",
  "codexSwitch.restartHint": "切换账号时会先关闭 Codex，更新登录和代理后再重启。",
  "codexSwitch.accounts": "账号",
  "codexProbe.auto": "五小时重置后自动发送",
  "codexProbe.test": "测试 · hi",
  "codexProbe.running": "执行中…",
  "codexProbe.refresh": "刷新额度",
  "codexProbe.hint": "gpt-5.6-luna · low。开启后在重置 1 分钟后发送 hi，额度为 0 则跳过。需保持 TokBar 运行，睡眠后唤醒补检。",
  "codexProbe.primary": "五小时剩余：{n}%",
  "codexProbe.secondary": "周额度剩余：{n}%",
  "codexProbe.reset": "五小时重置：{time}",
  "codexProbe.checked": "额度查询于：{time}",
  "codexProbe.next": "下次检查 / 测试：{time}",
  "codexProbe.success": "hi 发送成功。",
  "codexProbe.skipped": "已跳过：额度耗尽或当前不可用。",
  "codexProbe.ready": "额度已刷新。",
  "codexProbe.interrupted": "已记录发送尝试，完成状态未知，不会立即自动重发。",
  "codexProbe.attempted": "上次尝试：{time}",

  "codexSwitch.providers": "供应商",
  "codexSwitch.official": "官方 ChatGPT",
  "codexSwitch.officialDesc": "请求直接发往 ChatGPT。",
  "codexSwitch.current": "当前",
  "codexSwitch.signedIn": "已登录",
  "codexSwitch.signedInHint":
    "仍是当前登录账号 —— 选供应商只改变请求通道。",
  "codexSwitch.use": "切换",
  "codexSwitch.relaunch": "重启",
  "codexSwitch.working": "处理中…",
  "codexSwitch.edit": "编辑",
  "codexSwitch.delete": "删除",
  "codexSwitch.confirmDelete": "确认删除",
  "codexSwitch.cancel": "取消",
  "codexSwitch.save": "保存",
  "codexSwitch.addProvider": "添加供应商",
  "codexSwitch.addAccount": "添加账号",
  "codexSwitch.import": "从 CodexPlusPlus 导入",
  "codexSwitch.importHint":
    "在 CodexPlusPlus 的存储里找到 {n} 个账号。导入会把它们的登录复制过来，已有的会自动跳过。",
  "codexSwitch.saveCurrent": "收录当前账号",
  "codexSwitch.saveCurrentDesc":
    "检测到一个 Codex 登录，但还没收录。给它起个名字，以后才能切回来。",
  "codexSwitch.name": "名称",
  "codexSwitch.baseUrl": "Base URL",
  "codexSwitch.token": "Bearer Token",
  "codexSwitch.model": "模型",
  "codexSwitch.modelHint": "切换到该项时写入 config.toml 的顶层 model。",
  "codexSwitch.currentAccountName": "即将退出的账号名称",
  "codexSwitch.addAccountWarning":
    "添加账号会退出当前登录：先把 auth.json 冷备份到本地，再删除它。Codex 重启后请登录新账号，这里会自动收录。",
  "codexSwitch.pending": "{name} · 等待登录",
  "codexSwitch.pendingHint": "请在 Codex 登录 {name}，此处会自动收录。",
  "codexSwitch.captured": "账号 {name} 已登录并保存",
  "codexSwitch.noChange": "已经是当前项 —— 未做任何修改。",
  "codexSwitch.empty": "还没有账号或供应商。",
  "codexSwitch.noCodex": "该路径下没有找到 Codex 配置。",
  "codexSwitch.loadFailed": "读取 Codex 配置失败",

  // Session delete
  "sessions.delete": "删除",
  "sessions.deleteConfirm": "确认删除？",
  "sessions.deleteTitle": "删除这条会话的日志文件？",
  "sessions.deleteBody":
    "将删除磁盘上的 {size}。每日花费与 Token 统计会保留，但对话内容无法恢复。",
  "sessions.deleteShared":
    "已跳过：该日志文件里还有其他会话，删了会一并带走。",
  "sessions.deleteStale":
    "已跳过：日志文件在上次扫描后发生了变化，请刷新后重试。",
  "sessions.deleted": "已删除 —— 释放 {size}",
  "sessions.deleteFailed": "删除失败",
  // Delete button inside Codex itself
  "settings.codexInject": "在 Codex 界面内显示删除按钮",
  "settings.codexInjectDesc":
    "在 Codex 自己的侧边栏加上相同的删除操作。Codex 只有带调试端口启动才能被注入，所以打开此项会退出已在运行的 Codex 并重新打开一次。之后 TokBar 不会再自动拉起 Codex —— 你退出它就保持退出。",
  "settings.codexInjectPlatforms":
    "支持 macOS 和 Windows；Windows Microsoft Store 安装会自动检测。",
  "settings.codexInjectAttached": "已接入 Codex · 端口 {port}",
  "settings.codexInjectWaiting": "未接入 Codex",
  "settings.codexInjectNoAutoLaunch":
    "TokBar 不会自动把 Codex 拉回来。需要删除按钮时，从这里启动 Codex。",
  "settings.codexInjectRelaunch": "重启 Codex",
  "settings.codexInjectApp": "Codex 应用",
  "settings.codexInjectAppPlaceholder": "自动检测；填路径可指定",
  "settings.codexInjectConflict":
    "如果装了 CodexPlusPlus，请先退出它 —— 两者都用 9229 调试端口，会互抢同一个 Codex 窗口。",

  // Advanced page
  "nav.advanced": "高级",
  "advanced.desc":
    "这里的功能都会写入 TokBar 自身数据以外的位置：两项需手动开启的功能会改动 Codex 配置与登录，另一项会删除源日志。",
  "advanced.enable": "启用",
  "advanced.retention": "删除 30 天前的会话",
};

const dicts = { en, zh };

export type I18nKey = keyof typeof en;

interface I18nValue {
  lang: Lang;
  setLang: (lang: Lang) => void;
  t: (key: I18nKey, vars?: Record<string, string | number>) => string;
}

const I18nContext = createContext<I18nValue>({
  lang: "en",
  setLang: () => {},
  t: (k) => k,
});

const STORAGE_KEY = "tokbar-lang";

function detectLang(): Lang {
  const saved = localStorage.getItem(STORAGE_KEY);
  if (saved === "zh" || saved === "en") return saved;
  return navigator.language.toLowerCase().startsWith("zh") ? "zh" : "en";
}

export function I18nProvider({ children }: { children: ReactNode }) {
  const [lang, setLangState] = useState<Lang>(detectLang);

  const setLang = useCallback((l: Lang) => {
    localStorage.setItem(STORAGE_KEY, l);
    setLangState(l);
  }, []);

  // Keep the main window and the menu-bar quick panel in sync:
  // storage events fire in the other window when one changes language.
  useEffect(() => {
    const onStorage = (e: StorageEvent) => {
      if (e.key === STORAGE_KEY && (e.newValue === "zh" || e.newValue === "en")) {
        setLangState(e.newValue);
      }
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  const t = useCallback(
    (key: I18nKey, vars?: Record<string, string | number>) => {
      let s: string = dicts[lang][key] ?? en[key] ?? key;
      if (vars) {
        for (const [k, v] of Object.entries(vars)) {
          s = s.replace(`{${k}}`, String(v));
        }
      }
      return s;
    },
    [lang],
  );

  return (
    <I18nContext.Provider value={{ lang, setLang, t }}>
      {children}
    </I18nContext.Provider>
  );
}

export function useI18n() {
  return useContext(I18nContext);
}
