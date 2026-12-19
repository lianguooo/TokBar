import { invoke } from "@tauri-apps/api/core";
import {
  listen,
  type EventCallback,
  type UnlistenFn,
} from "@tauri-apps/api/event";

/** True inside the Tauri app; false in a plain browser (dev preview /
 *  design QA), where deterministic mock data is served instead. */
export const IN_TAURI = "__TAURI_INTERNALS__" in window;

const call = <T,>(cmd: string, args?: Record<string, unknown>): Promise<T> =>
  IN_TAURI
    ? invoke<T>(cmd, args)
    : import("./mockApi").then((m) => m.mockInvoke<T>(cmd, args));

/** `listen()` that no-ops in the browser preview. */
export function onEvent<T>(
  event: string,
  handler: EventCallback<T>,
): Promise<UnlistenFn> {
  return IN_TAURI ? listen(event, handler) : Promise.resolve(() => {});
}

export type CostMode = "auto" | "calculate" | "display";
export type RangeKey = "today" | "7d" | "30d" | "90d" | "all";

export interface Totals {
  cost: number;
  inputTokens: number;
  outputTokens: number;
  cacheCreationTokens: number;
  cacheReadTokens: number;
  totalTokens: number;
  requests: number;
  sessions: number;
  activeDays: number;
}

export interface AgentBreakdown {
  agent: string;
  cost: number;
  totalTokens: number;
  requests: number;
  sessions: number;
}

export interface Overview {
  totals: Totals;
  byAgent: AgentBreakdown[];
}

export interface DailyRow {
  date: string;
  agent: string;
  cost: number;
  inputTokens: number;
  outputTokens: number;
  cacheCreationTokens: number;
  cacheReadTokens: number;
  totalTokens: number;
  requests: number;
}

export interface ModelRow {
  model: string;
  cost: number;
  inputTokens: number;
  outputTokens: number;
  cacheCreationTokens: number;
  cacheReadTokens: number;
  totalTokens: number;
  requests: number;
}

export interface SessionRow {
  sessionId: string;
  agent: string;
  project: string;
  /** Session title (first user message); empty when unavailable. */
  title: string;
  firstTs: number;
  lastTs: number;
  cost: number;
  totalTokens: number;
  requests: number;
  models: string;
  cacheReadTokens?: number;
}

export interface ProjectRow {
  project: string;
  cost: number;
  totalTokens: number;
  requests: number;
  sessions: number;
}

export interface Block {
  id: string;
  startMs: number;
  endMs: number;
  actualEndMs: number | null;
  isActive: boolean;
  isGap: boolean;
  cost: number;
  totalTokens: number;
  requests: number;
  models: string[];
  burnRateTpm: number | null;
  burnRateCostPerHour: number | null;
}

export interface ScanStats {
  unpricedModels?: string[];
  filesTotal: number;
  filesParsed: number;
  filesRemoved: number;
  entriesInserted: number;
  durationMs: number;
}

export interface SourceInfo {
  agent: string;
  dirs: string[];
  fileCount: number;
}

export interface RetentionSourcePreview {
  agent: string;
  sessions: number;
  files: number;
  bytes: number;
  totalTokens: number;
  totalCost: number;
}

export interface RetentionPreview {
  retentionDays: number;
  cutoffMs: number;
  sessions: number;
  files: number;
  bytes: number;
  totalTokens: number;
  totalCost: number;
  skippedSessions: number;
  sources: RetentionSourcePreview[];
}

export interface RetentionResult {
  preview: RetentionPreview;
  archivedFiles: number;
  deletedFiles: number;
  pendingFiles: number;
}

// --- Opt-in features -----------------------------------------------------
// Both default to off and are gated in Rust as well, so a disabled feature
// cannot be reached even if the UI is bypassed.

export interface CodexInjectStatus {
  /** Supervisor thread is alive. */
  running: boolean;
  /** CDP connected and the delete button installed in Codex. */
  attached: boolean;
  debugPort: number;
  codexAppPath: string;
  lastError: string;
  /** Codex is up but has no debug port, so it must be relaunched. */
  needsRelaunch: boolean;
}

export interface FeatureFlags {
  codexSwitchEnabled: boolean;
  /** 手动开启：Antigravity 桌面版账号切换 */
  antigravitySwitchEnabled: boolean;
  sessionDeleteEnabled: boolean;
  /** Agents whose logs are one file per session; only these can be deleted
   *  one at a time. Comes from the backend so the list cannot drift. */
  sessionDeleteAgents: string[];
  /** Nested under sessionDelete: show the delete button inside Codex itself. */
  codexInjectEnabled: boolean;
  /** Override for the Codex app bundle; empty means autodetect. */
  codexAppPath: string;
  codexInjectStatus: CodexInjectStatus;
}

export type FeatureFlagKey =
  | "codexSwitch"
  | "antigravitySwitch"
  | "sessionDelete"
  | "codexInject";

/** 账号关联的 ClashFast 节点绑定；nodeId 为空字符串表示不指定节点。 */
export interface ClashFastNodeBinding {
  nodeId: string;
  nodeName: string;
  nodeSource: string;
}

/** ClashFast /wayline/nodesV3 返回的单个可代理节点。 */
export interface ClashFastNode {
  id: string;
  name: string;
  source: string;
}

/** ClashFast 节点目录快照。 */
export interface ClashFastCatalog {
  ready: boolean;
  revision: string;
  nodes: ClashFastNode[];
  error: string;
}

/** 空 ClashFast 节点绑定常量。 */
export const EMPTY_CLASHFAST_NODE: ClashFastNodeBinding = {
  nodeId: "",
  nodeName: "",
  nodeSource: "",
};

export interface CodexProbeState {
  enabled: boolean;
  quota: { primary: CodexQuotaWindow; secondary: CodexQuotaWindow | null; allowed: boolean } | null;
  nextRunAt: number | null;
  checkedAt: number | null;
  attemptedAt: number | null;
  status: string;
  error: string | null;
}
export interface CodexQuotaWindow {
  windowSeconds?: number | null;
  remainingPercent: number;
  resetAt: number | null;
}

export interface CodexAccount {
  id: string;
  name: string;
  /** Model written to config.toml when this account is selected. */
  model: string;
  /** 可选绑定的 ClashFast 节点 */
  clashfastNode?: ClashFastNodeBinding;
}

/** Antigravity 账号元数据 */
export interface AntigravityAccount {
  id: string;
  name: string;
  /** 可选绑定的 ClashFast 节点 */
  clashfastNode?: ClashFastNodeBinding;
}

/** Antigravity 账号切换面板完整状态 */
export interface AntigravitySwitchState {
  accounts: AntigravityAccount[];
  liveAccountId: string;
  currentAccountId: string;
  pendingAccount: AntigravityAccount | null;
  requiresCurrentAccountName: boolean;
  capturedAccount: AntigravityAccount | null;
}

/** Antigravity 账号操作返回结果 */
export interface AntigravitySwitchResult {
  state: AntigravitySwitchState;
  changed: boolean;
  message: string;
}

export interface CodexProvider {
  id: string;
  name: string;
  baseUrl: string;
  experimentalBearerToken: string;
  model: string;
}

export interface CodexSelection {
  kind: "account" | "provider";
  id: string;
  name: string;
}

export interface CodexSwitchState {
  accounts: CodexAccount[];
  providers: CodexProvider[];
  /** Selected provider id; empty means official ChatGPT. */
  currentProvider: string;
  officialMode: boolean;
  /** Account `auth.json` currently holds — set in provider mode too. */
  liveAccountId: string;
  /** Account that is the current switch target; empty in provider mode, so
   *  the account row always stays clickable as the way back. */
  currentAccountId: string;
  pendingAccount: CodexAccount | null;
  /** A login exists but is not saved yet, so it cannot be switched back to. */
  requiresCurrentAccountName: boolean;
  selection: CodexSelection | null;
  displayName: string;
  codexHome: string;
  /** Set once when a pending sign-in was adopted during this read. */
  capturedAccount: CodexAccount | null;
  /** Accounts in CodexPlusPlus's store that are not already saved here. */
  importableAccounts: number;
}

export interface CodexSwitchResult {
  state: CodexSwitchState;
  /** False when the config already matched and nothing was written. */
  changed: boolean;
  message: string;
}

export interface SessionDeletePreview {
  agent: string;
  sessionId: string;
  files: number;
  bytes: number;
  totalTokens: number;
  totalCost: number;
  /** Skipped: the log file also holds other sessions. */
  sharedFiles: number;
  /** Skipped: the log file changed since the last scan. */
  staleFiles: number;
}

export interface SessionDeleteResult {
  preview: SessionDeletePreview;
  archivedFiles: number;
  deletedFiles: number;
  pendingFiles: number;
}

export interface QueryParams {
  sinceMs?: number;
  untilMs?: number;
  costMode?: CostMode;
}

/** Start of local day, `days - 1` days ago (so "7d" covers today + 6 prior days). */
export function rangeToSinceMs(range: RangeKey): number | undefined {
  if (range === "all") return undefined;
  const days = { today: 1, "7d": 7, "30d": 30, "90d": 90 }[range];
  const start = new Date();
  start.setHours(0, 0, 0, 0);
  // Calendar arithmetic keeps the boundary at local midnight across DST.
  start.setDate(start.getDate() - (days - 1));
  return start.getTime();
}

export const api = {
  refreshData: () => call<ScanStats>("refresh_data"),
  /** Pull the latest LiteLLM pricing table and re-price all usage.
   *  Resolves to the number of models in the refreshed table. */
  refreshPricing: () => call<number>("refresh_pricing"),
  getOverview: (p: QueryParams) => call<Overview>("get_overview", { ...p }),
  getDaily: (p: QueryParams) => call<DailyRow[]>("get_daily", { ...p }),
  /** Same row shape as getDaily, bucketed by local hour ("HH:00"). */
  getHourly: (p: QueryParams) => call<DailyRow[]>("get_hourly", { ...p }),
  getModels: (p: QueryParams) => call<ModelRow[]>("get_models", { ...p }),
  getSessions: (p: QueryParams & { limit?: number }) =>
    call<SessionRow[]>("get_sessions", { ...p }),
  getProjects: (p: QueryParams & { limit?: number }) =>
    call<ProjectRow[]>("get_projects", { ...p }),
  getBlocks: (p: { sinceMs?: number; costMode?: CostMode }) =>
    call<Block[]>("get_blocks", { ...p }),
  getSources: () => call<SourceInfo[]>("get_sources"),
  previewRetention: () => call<RetentionPreview>("preview_retention"),
  cleanupOldSessions: () => call<RetentionResult>("cleanup_old_sessions"),
  getSessionModels: (
    agent: string,
    sessionId: string,
    costMode?: CostMode,
    range?: Pick<QueryParams, "sinceMs" | "untilMs">,
  ) => call<ModelRow[]>("get_session_models", {
    agent, sessionId, costMode, sinceMs: range?.sinceMs, untilMs: range?.untilMs,
  }),
  getFeatureFlags: () => call<FeatureFlags>("get_feature_flags"),
  setFeatureFlag: (flag: FeatureFlagKey, enabled: boolean) =>
    call<FeatureFlags>("set_feature_flag", { flag, enabled }),

  /** 拉取运行中 ClashFast 内核的所有可代理节点列表 */
  clashfastNodes: () => call<ClashFastCatalog>("clashfast_nodes"),

  codexSwitchState: () => call<CodexSwitchState>("codex_switch_state"),
  codexSwitchSelect: (kind: "account" | "provider", id: string) =>
    call<CodexSwitchResult>("codex_switch_select", { kind, id }),
  codexSwitchOfficial: () => call<CodexSwitchResult>("codex_switch_official"),
  codexProviderCreate: (p: {
    name: string;
    baseUrl: string;
    bearerToken: string;
    model: string;
  }) => call<CodexSwitchResult>("codex_provider_create", { ...p }),
  codexProviderUpdate: (p: {
    id: string;
    name: string;
    baseUrl: string;
    bearerToken: string;
    model: string;
  }) => call<CodexSwitchResult>("codex_provider_update", { ...p }),
  codexProviderDelete: (id: string) =>
    call<CodexSwitchResult>("codex_provider_delete", { id }),
  /** Account-scoped quota and opt-in background probes. */
  codexAccountProbeStates: () => call<Record<string, CodexProbeState>>("codex_account_probe_states"),
  codexAccountProbe: (id: string, action: "test" | "refresh" | "enable", enabled?: boolean) =>
    call<CodexProbeState>("codex_account_probe", { id, action, enabled }),
  /** Copy account archives across from CodexPlusPlus. */
  codexImportAccounts: () => call<CodexSwitchResult>("codex_import_accounts"),
  /** 收录当前 Codex 登录账号（不退出，支持可选 ClashFast 节点） */
  codexAccountCapture: (
    name: string,
    model: string,
    clashfastNode?: ClashFastNodeBinding,
  ) =>
    call<CodexSwitchResult>("codex_account_capture", {
      name,
      model,
      clashfastNode,
    }),
  /** 添加新 Codex 账号（支持可选 ClashFast 节点） */
  codexAccountAdd: (p: {
    name: string;
    currentAccountName: string;
    model: string;
    clashfastNode?: ClashFastNodeBinding;
  }) => call<CodexSwitchResult>("codex_account_add", { ...p }),
  /** 修改 Codex 账号名称、模型与可选 ClashFast 节点 */
  codexAccountUpdate: (p: {
    id: string;
    name: string;
    model: string;
    clashfastNode?: ClashFastNodeBinding;
  }) => call<CodexSwitchResult>("codex_account_update", { ...p }),
  codexAccountDelete: (id: string) =>
    call<CodexSwitchResult>("codex_account_delete", { id }),

  /** Antigravity 账号切换接口 */
  antigravitySwitchState: () =>
    call<AntigravitySwitchState>("antigravity_switch_state"),
  antigravitySwitchSelect: (id: string) =>
    call<AntigravitySwitchResult>("antigravity_switch_select", { id }),
  antigravityAccountCapture: (
    name: string,
    clashfastNode?: ClashFastNodeBinding,
  ) =>
    call<AntigravitySwitchResult>("antigravity_account_capture", {
      name,
      clashfastNode,
    }),
  antigravityAccountAdd: (p: {
    name: string;
    currentAccountName: string;
    clashfastNode?: ClashFastNodeBinding;
  }) => call<AntigravitySwitchResult>("antigravity_account_add", { ...p }),
  antigravityAccountUpdate: (p: {
    id: string;
    name: string;
    clashfastNode?: ClashFastNodeBinding;
  }) => call<AntigravitySwitchResult>("antigravity_account_update", { ...p }),
  antigravityAccountDelete: (id: string) =>
    call<AntigravitySwitchResult>("antigravity_account_delete", { id }),

  setCodexAppPath: (path: string) =>
    call<FeatureFlags>("set_codex_app_path", { path }),
  /** Relaunch Codex with the debug port and reattach. */
  codexInjectRestart: () => call<FeatureFlags>("codex_inject_restart"),

  previewSessionDelete: (agent: string, sessionId: string) =>
    call<SessionDeletePreview>("preview_session_delete", { agent, sessionId }),
  deleteSession: (agent: string, sessionId: string) =>
    call<SessionDeleteResult>("delete_session", { agent, sessionId }),

  getTrayMode: () => call<string>("get_tray_mode"),
  setTrayMode: (mode: string) => call<void>("set_tray_mode", { mode }),
  showMainWindow: () => call<void>("show_main_window"),
};
