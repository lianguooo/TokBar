// Deterministic mock backend for the browser preview (design QA).
// Loaded lazily by api.ts only when the app runs outside Tauri, so it
// never affects the packaged app. Data is seeded, not random: reloading
// the page renders identical numbers, which keeps screenshot diffs clean.

import type {
  AntigravityAccount,
  AntigravitySwitchResult,
  AntigravitySwitchState,
  Block,
  ClashFastCatalog,
  ClashFastNodeBinding,
  CodexAccount,
  CodexProbeState,
  CodexProvider,
  CodexSwitchResult,
  CodexSwitchState,
  DailyRow,
  FeatureFlags,
  ModelRow,
  Overview,
  ProjectRow,
  RetentionPreview,
  RetentionResult,
  ScanStats,
  SessionDeletePreview,
  SessionDeleteResult,
  SessionRow,
  SourceInfo,
} from "./api";

// --- Opt-in features -----------------------------------------------------
// Seeded so the browser preview can exercise the switcher and the delete
// confirmation without a Codex install. Mutations are in-memory only.

const flags: FeatureFlags = {
  codexSwitchEnabled: false,
  antigravitySwitchEnabled: false,
  sessionDeleteEnabled: false,
  sessionDeleteAgents: ["claude-code", "codex"],
  codexInjectEnabled: false,
  codexAppPath: "",
  codexInjectStatus: {
    running: false,
    attached: false,
    debugPort: 9229,
    codexAppPath: "/Applications/ChatGPT.app",
    lastError: "",
    needsRelaunch: false,
  },
};

let mockAccounts: CodexAccount[] = [
  { id: "acct-plus", name: "plus", model: "" },
];
let mockAgyAccounts: AntigravityAccount[] = [
  {
    id: "agy-main",
    name: "main",
    clashfastNode: {
      nodeId: "a".repeat(64),
      nodeName: "US-01",
      nodeSource: "当前配置",
    },
  },
];
let mockAgyLiveId = "agy-main";

const mockClashFastCatalog: ClashFastCatalog = {
  ready: true,
  revision: "f".repeat(64),
  nodes: [
    { id: "a".repeat(64), name: "US-01", source: "当前配置" },
    { id: "b".repeat(64), name: "JP-02", source: "订阅示例" },
  ],
  error: "",
};

/** 构造浏览器预览用的 Antigravity 切换状态 */
function agyState(): AntigravitySwitchState {
  return {
    accounts: mockAgyAccounts,
    liveAccountId: mockAgyLiveId,
    currentAccountId: mockAgyLiveId,
    pendingAccount: null,
    requiresCurrentAccountName: false,
    capturedAccount: null,
  };
}

/** 构造浏览器预览用的 Antigravity 切换返回体 */
function agyResult(message: string, changed = true): AntigravitySwitchResult {
  return { state: agyState(), changed, message };
}
let mockProviders: CodexProvider[] = [
  {
    id: "provider-relay",
    name: "relay",
    baseUrl: "https://relay.example.com/v1",
    experimentalBearerToken: "sk-mock-token",
    model: "gpt-5.2-codex",
  },
];
const mockProbes: Record<string, CodexProbeState> = {};
let mockCurrentProvider = "";
/** Whoever auth.json holds. Unchanged by provider switches, on purpose. */
let mockLiveAccountId = "acct-plus";

function codexState(captured: CodexAccount | null = null): CodexSwitchState {
  const officialMode = mockCurrentProvider === "";
  return {
    accounts: mockAccounts,
    providers: mockProviders,
    currentProvider: mockCurrentProvider,
    officialMode,
    liveAccountId: mockLiveAccountId,
    currentAccountId: officialMode ? mockLiveAccountId : "",
    pendingAccount: null,
    requiresCurrentAccountName: false,
    selection: null,
    displayName:
      mockProviders.find((p) => p.id === mockCurrentProvider)?.name ??
      mockAccounts.find((a) => a.id === mockLiveAccountId)?.name ??
      "ChatGPT",
    codexHome: "/Users/preview/.codex",
    capturedAccount: captured,
    importableAccounts: mockAccounts.some((a) => a.name === "pro") ? 0 : 1,
  };
}

function codexResult(message: string, changed = true): CodexSwitchResult {
  return { state: codexState(), changed, message };
}

function sessionDeletePreview(args?: Record<string, unknown>): SessionDeletePreview {
  return {
    agent: String(args?.agent ?? "codex"),
    sessionId: String(args?.sessionId ?? "session"),
    files: 1,
    bytes: 268_412,
    totalTokens: 184_233,
    totalCost: 1.82,
    sharedFiles: 0,
    staleFiles: 0,
  };
}

/** Small LCG; stable across reloads for a given seed. */
function makeRng(seed: number) {
  let s = seed >>> 0;
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0;
    return s / 4294967296;
  };
}

const AGENTS = ["claude-code", "codex", "kimi", "antigravity"] as const;
/** Rough daily spend scale per agent, in USD. */
const AGENT_SCALE: Record<string, number> = {
  "claude-code": 27.4,
  codex: 9.6,
  kimi: 1.7,
  antigravity: 3.2,
};
const AGENT_MODELS: Record<string, [string, number][]> = {
  "claude-code": [
    ["claude-sonnet-4-5-20250929", 0.63],
    ["claude-opus-4-5-20251101", 0.37],
  ],
  codex: [["gpt-5.2-codex", 1]],
  kimi: [["kimi-k2.6", 1]],
  antigravity: [["gemini-3.8-flash", 0.7], ["gemini-4-neon", 0.3]],
};
const PROJECTS = [
  "TokBar",
  "meridian-api",
  "ledger-sync",
  "blog-astro",
  "infra-scripts",
];

const DAY = 86_400_000;

function startOfToday(): number {
  const d = new Date();
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

function fmtDate(ms: number): string {
  const d = new Date(ms);
  const mm = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  return `${d.getFullYear()}-${mm}-${dd}`;
}

function emptyRow(date: string, agent: string): DailyRow {
  return {
    date,
    agent,
    cost: 0,
    inputTokens: 0,
    outputTokens: 0,
    cacheCreationTokens: 0,
    cacheReadTokens: 0,
    totalTokens: 0,
    requests: 0,
  };
}

/** Fill token/request fields from a cost figure, with seeded jitter. */
function fill(row: DailyRow, cost: number, rnd: () => number): DailyRow {
  row.cost = cost;
  row.inputTokens = Math.round(cost * 41_000 * (0.8 + rnd() * 0.4));
  row.outputTokens = Math.round(cost * 12_500 * (0.8 + rnd() * 0.4));
  row.cacheCreationTokens = Math.round(cost * 96_000 * (0.7 + rnd() * 0.6));
  row.cacheReadTokens = Math.round(cost * 690_000 * (0.7 + rnd() * 0.6));
  row.totalTokens =
    row.inputTokens +
    row.outputTokens +
    row.cacheCreationTokens +
    row.cacheReadTokens;
  row.requests = Math.max(1, Math.round(cost * 11 * (0.7 + rnd() * 0.6)));
  return row;
}

/** Per-(day, agent) usage for the last 120 days, weekday-weighted. */
function allDaily(): DailyRow[] {
  const rnd = makeRng(20260703);
  const today = startOfToday();
  const rows: DailyRow[] = [];
  for (let back = 119; back >= 0; back--) {
    const dayMs = today - back * DAY;
    const weekday = new Date(dayMs).getDay();
    const weekend = weekday === 0 || weekday === 6;
    for (const agent of AGENTS) {
      // Some quiet days; weekends lighter.
      if (rnd() < (weekend ? 0.45 : 0.12)) continue;
      const scale = AGENT_SCALE[agent] * (weekend ? 0.35 : 1);
      const cost = scale * (0.25 + rnd() * 1.5);
      rows.push(fill(emptyRow(fmtDate(dayMs), agent), cost, rnd));
    }
  }
  return rows;
}

const DAILY = allDaily();

function inRange(row: DailyRow, sinceMs?: number, untilMs?: number): boolean {
  const ms = new Date(`${row.date}T12:00:00`).getTime();
  if (sinceMs != null && ms < sinceMs) return false;
  if (untilMs != null && ms >= untilMs) return false;
  return true;
}

function filtered(args?: Record<string, unknown>): DailyRow[] {
  const sinceMs = args?.sinceMs as number | undefined;
  const untilMs = args?.untilMs as number | undefined;
  return DAILY.filter((r) => inRange(r, sinceMs, untilMs));
}

function overview(rows: DailyRow[]): Overview {
  const totals = {
    cost: 0,
    inputTokens: 0,
    outputTokens: 0,
    cacheCreationTokens: 0,
    cacheReadTokens: 0,
    totalTokens: 0,
    requests: 0,
    sessions: 0,
    activeDays: new Set(rows.map((r) => r.date)).size,
  };
  const byAgent = new Map<
    string,
    { agent: string; cost: number; totalTokens: number; requests: number; sessions: number }
  >();
  for (const r of rows) {
    totals.cost += r.cost;
    totals.inputTokens += r.inputTokens;
    totals.outputTokens += r.outputTokens;
    totals.cacheCreationTokens += r.cacheCreationTokens;
    totals.cacheReadTokens += r.cacheReadTokens;
    totals.totalTokens += r.totalTokens;
    totals.requests += r.requests;
    const a = byAgent.get(r.agent) ?? {
      agent: r.agent,
      cost: 0,
      totalTokens: 0,
      requests: 0,
      sessions: 0,
    };
    a.cost += r.cost;
    a.totalTokens += r.totalTokens;
    a.requests += r.requests;
    byAgent.set(r.agent, a);
  }
  for (const a of byAgent.values()) {
    a.sessions = Math.max(1, Math.round(a.requests / 23));
    totals.sessions += a.sessions;
  }
  return {
    totals,
    byAgent: [...byAgent.values()].sort((x, y) => y.cost - x.cost),
  };
}

function hourly(): DailyRow[] {
  const rnd = makeRng(42);
  const rows: DailyRow[] = [];
  for (let h = 8; h <= 23; h++) {
    // Morning ramp, afternoon dip, evening peak.
    const hump =
      h < 12 ? (h - 7) / 5 : h < 15 ? 0.4 : h < 20 ? 0.7 + (h - 15) * 0.12 : 1.1;
    for (const agent of AGENTS) {
      if (rnd() < 0.35) continue;
      const cost = AGENT_SCALE[agent] * 0.09 * hump * (0.5 + rnd());
      rows.push(
        fill(emptyRow(`${String(h).padStart(2, "0")}:00`, agent), cost, rnd),
      );
    }
  }
  return rows;
}

function models(rows: DailyRow[]): ModelRow[] {
  const acc = new Map<string, ModelRow>();
  for (const r of rows) {
    for (const [model, share] of AGENT_MODELS[r.agent] ?? []) {
      const m =
        acc.get(model) ??
        ({
          model,
          cost: 0,
          inputTokens: 0,
          outputTokens: 0,
          cacheCreationTokens: 0,
          cacheReadTokens: 0,
          totalTokens: 0,
          requests: 0,
        } as ModelRow);
      m.cost += r.cost * share;
      m.inputTokens += Math.round(r.inputTokens * share);
      m.outputTokens += Math.round(r.outputTokens * share);
      m.cacheCreationTokens += Math.round(r.cacheCreationTokens * share);
      m.cacheReadTokens += Math.round(r.cacheReadTokens * share);
      m.totalTokens += Math.round(r.totalTokens * share);
      m.requests += Math.round(r.requests * share);
      acc.set(model, m);
    }
  }
  return [...acc.values()].sort((a, b) => b.cost - a.cost);
}

const previewNow = Date.now();

function sessions(args?: Record<string, unknown>): SessionRow[] {
  const rnd = makeRng(777);
  const sinceMs = (args?.sinceMs as number | undefined) ?? 0;
  const untilMs = (args?.untilMs as number | undefined) ?? Infinity;
  const out: SessionRow[] = [];
  for (let i = 0; i < 24; i++) {
    const agent = AGENTS[i % AGENTS.length];
    const lastTs = previewNow - Math.round(rnd() * 28 * DAY);
    const cost = AGENT_SCALE[agent] * (0.1 + rnd() * 0.9);
    out.push({
      sessionId: `${agent.slice(0, 2)}-${(rnd() * 0xffffff) .toString(16).slice(0, 6)}${i}`,
      agent,
      project: PROJECTS[Math.floor(rnd() * PROJECTS.length)],
      title: ["Refactor the auth module", "Fix billing rounding bug", "Add dark mode toggle", "Investigate slow startup"][i % 4],
      firstTs: lastTs - Math.round((0.4 + rnd() * 3) * 3_600_000),
      lastTs,
      cost,
      totalTokens: Math.round(cost * 830_000),
      requests: Math.max(2, Math.round(cost * 12)),
      models: agent === "codex"
        ? "gpt-6.2-astra·high,gpt-6.2-astra-fast·xhigh,gpt-6.2-astra-ultrafast·xhigh"
        : (AGENT_MODELS[agent] ?? []).map(([m]) => m).join(","),
    });
  }
  return out.filter((s) => s.lastTs >= sinceMs && s.lastTs < untilMs).sort((a, b) => b.lastTs - a.lastTs);
}

function sessionModels(args?: Record<string, unknown>): ModelRow[] {
  const session = sessions(args).find((s) => s.agent === args?.agent && s.sessionId === args?.sessionId);
  if (!session) return [];
  const names = session.models.split(",");
  return names.map((model, i) => {
    const part = (total: number) => Math.floor(total * (i + 1) / names.length) - Math.floor(total * i / names.length);
    const totalTokens = part(session.totalTokens);
    const outputTokens = Math.floor(totalTokens * 0.05);
    return {
      model, totalTokens, outputTokens, inputTokens: totalTokens - outputTokens,
      cacheReadTokens: 0, cacheCreationTokens: 0, requests: part(session.requests),
      cost: session.cost / names.length,
    };
  });
}

function projects(rows: DailyRow[]): ProjectRow[] {
  const rnd = makeRng(99);
  const total = rows.reduce((s, r) => s + r.cost, 0);
  const shares = [0.41, 0.24, 0.17, 0.11, 0.07];
  return PROJECTS.map((project, i) => {
    const cost = total * shares[i] * (0.9 + rnd() * 0.2);
    return {
      project,
      cost,
      totalTokens: Math.round(cost * 810_000),
      requests: Math.max(1, Math.round(cost * 10.7)),
      sessions: Math.max(1, Math.round(cost / 9.3)),
    };
  }).sort((a, b) => b.cost - a.cost);
}

function blocks(): Block[] {
  const rnd = makeRng(5);
  const now = Date.now();
  const hour = 3_600_000;
  const alignedNow = Math.floor(now / hour) * hour;
  const out: Block[] = [];
  // A handful of completed 5h blocks over the last two days + one live.
  for (let i = 5; i >= 1; i--) {
    const start = alignedNow - i * 9 * hour;
    const cost = 4.3 + rnd() * 21;
    out.push({
      id: `blk-${i}`,
      startMs: start,
      endMs: start + 5 * hour,
      actualEndMs: start + Math.round((2.1 + rnd() * 2.6) * hour),
      isActive: false,
      isGap: false,
      cost,
      totalTokens: Math.round(cost * 840_000),
      requests: Math.max(3, Math.round(cost * 11)),
      models: AGENT_MODELS["claude-code"].map(([m]) => m),
      burnRateTpm: null,
      burnRateCostPerHour: null,
    });
  }
  const liveStart = alignedNow - 2 * hour;
  out.push({
    id: "blk-live",
    startMs: liveStart,
    endMs: liveStart + 5 * hour,
    actualEndMs: null,
    isActive: true,
    isGap: false,
    cost: 12.47,
    totalTokens: 9_882_340,
    requests: 141,
    models: [
      "claude-sonnet-4-5-20250929",
      "claude-opus-4-5-20251101",
      "gpt-5.2-codex",
    ],
    burnRateTpm: 68_430,
    burnRateCostPerHour: 5.93,
  });
  return out.reverse();
}

function sources(): SourceInfo[] {
  const home = "~/";
  const active: [string, string[], number][] = [
    ["claude-code", [`${home}.claude/projects`], 412],
    ["codex", [`${home}.codex/sessions`, `${home}.codex/archived_sessions`], 187],
    ["kimi", [`${home}.kimi/sessions`], 36],
    ["antigravity", [`${home}.gemini/antigravity/conversations`], 24],
  ];
  const inactive = [
    "gemini",
    "copilot",
    "qwen",
    "opencode",
    "openclaw",
    "amp",
    "goose",
    "droid",
    "pi",
    "codebuff",
    "hermes",
    "kilo",
  ];
  return [
    ...active.map(([agent, dirs, fileCount]) => ({ agent, dirs, fileCount })),
    ...inactive.map((agent) => ({
      agent,
      dirs: [`${home}.${agent}`],
      fileCount: 0,
    })),
  ];
}

let trayMode = "cost";
let retentionCleaned = false;

function retentionPreview(): RetentionPreview {
  if (retentionCleaned) {
    return {
      retentionDays: 30,
      cutoffMs: Date.now() - 30 * DAY,
      sessions: 0,
      files: 0,
      bytes: 0,
      totalTokens: 0,
      totalCost: 0,
      skippedSessions: 18,
      sources: [],
    };
  }
  return {
    retentionDays: 30,
    cutoffMs: Date.now() - 30 * DAY,
    sessions: 84,
    files: 84,
    bytes: 186_646_528,
    totalTokens: 43_820_000,
    totalCost: 286.47,
    skippedSessions: 18,
    sources: [
      {
        agent: "claude-code",
        sessions: 57,
        files: 57,
        bytes: 139_460_608,
        totalTokens: 31_240_000,
        totalCost: 224.31,
      },
      {
        agent: "codex",
        sessions: 27,
        files: 27,
        bytes: 47_185_920,
        totalTokens: 12_580_000,
        totalCost: 62.16,
      },
    ],
  };
}

export async function mockInvoke<T>(
  cmd: string,
  args?: Record<string, unknown>,
): Promise<T> {
  // Brief delay so loading states are visible and realistic in preview.
  await new Promise((r) => setTimeout(r, 90));
  switch (cmd) {
    case "refresh_data":
      return {
        filesTotal: 659,
        unpricedModels: ["relay/custom-pro", "local/testing-model"],
        filesParsed: 3,
        filesRemoved: 0,
        entriesInserted: 42,
        durationMs: 187,
      } satisfies ScanStats as T;
    case "refresh_pricing":
      return 391 as T;
    case "get_overview":
      return overview(filtered(args)) as T;
    case "get_daily":
      return filtered(args) as T;
    case "get_hourly":
      return hourly() as T;
    case "get_models":
      return models(filtered(args)) as T;
    case "get_sessions":
      return sessions(args) as T;
    case "get_projects":
      return projects(filtered(args)) as T;
    case "get_blocks":
      return blocks() as T;
    case "get_sources":
      return sources() as T;
    case "preview_retention":
      return retentionPreview() as T;
    case "cleanup_old_sessions": {
      const preview = retentionPreview();
      retentionCleaned = true;
      return {
        preview,
        archivedFiles: preview.files,
        deletedFiles: preview.files,
        pendingFiles: 0,
      } satisfies RetentionResult as T;
    }
    case "get_session_models":
      return sessionModels(args) as T;
    case "get_feature_flags":
      return { ...flags } as T;
    case "set_feature_flag": {
      const enabled = args?.enabled === true;
      if (args?.flag === "codexSwitch") flags.codexSwitchEnabled = enabled;
      else if (args?.flag === "antigravitySwitch")
        flags.antigravitySwitchEnabled = enabled;
      else if (args?.flag === "codexInject") flags.codexInjectEnabled = enabled;
      else {
        flags.sessionDeleteEnabled = enabled;
        if (!enabled) flags.codexInjectEnabled = false;
      }
      flags.codexInjectStatus = {
        ...flags.codexInjectStatus,
        running: flags.sessionDeleteEnabled && flags.codexInjectEnabled,
        attached: flags.sessionDeleteEnabled && flags.codexInjectEnabled,
      };

      return { ...flags } as T;
    }
    case "clashfast_nodes":
      return structuredClone(mockClashFastCatalog) as T;
    case "codex_account_probe_states":
      return structuredClone(mockProbes) as T;
    case "codex_account_probe": {
      const id = String(args?.id ?? "");
      const now = Math.floor(Date.now() / 1000);
      const value = mockProbes[id] ?? {
        enabled: false, quota: { allowed: true, primary: { remainingPercent: 80, resetAt: now + 3600 },
          secondary: { remainingPercent: 65, resetAt: now + 86400 } },
        nextRunAt: null, checkedAt: null, attemptedAt: null, status: "", error: null,
      };
      if (args?.action === "enable") value.enabled = args?.enabled === true;
      value.checkedAt = now;
      value.status = args?.action === "test" ? "success" : "ready";
      if (args?.action === "test") value.attemptedAt = now;
      value.nextRunAt = value.enabled ? (value.quota?.primary.resetAt ?? now + 3600) + 60 : null;
      mockProbes[id] = value;
      return structuredClone(value) as T;
    }
    case "codex_switch_state":
      return codexState() as T;
    case "codex_switch_select": {
      const id = String(args?.id ?? "");
      mockCurrentProvider = args?.kind === "provider" ? id : "";
      if (args?.kind === "account") mockLiveAccountId = id;
      return codexResult(`Switched to ${id}`) as T;
    }
    case "codex_switch_official": {
      const changed = mockCurrentProvider !== "";
      mockCurrentProvider = "";
      return codexResult("Switched to official ChatGPT", changed) as T;
    }
    case "codex_provider_create": {
      const provider: CodexProvider = {
        id: `provider-${mockProviders.length + 1}`,
        name: String(args?.name ?? "provider"),
        baseUrl: String(args?.baseUrl ?? ""),
        experimentalBearerToken: String(args?.bearerToken ?? ""),
        model: String(args?.model ?? ""),
      };
      mockProviders = [...mockProviders, provider];
      mockCurrentProvider = provider.id;
      return codexResult(`Added provider ${provider.name}`) as T;
    }
    case "codex_provider_update": {
      mockProviders = mockProviders.map((p) =>
        p.id === args?.id
          ? {
              ...p,
              name: String(args?.name ?? p.name),
              baseUrl: String(args?.baseUrl ?? p.baseUrl),
              experimentalBearerToken: String(args?.bearerToken ?? ""),
              model: String(args?.model ?? p.model),
            }
          : p,
      );
      return codexResult("Updated provider") as T;
    }
    case "codex_provider_delete":
      mockProviders = mockProviders.filter((p) => p.id !== args?.id);
      return codexResult("Deleted provider") as T;
    case "codex_import_accounts": {
      const account: CodexAccount = { id: "acct-pro-imported", name: "pro", model: "gpt-5.2-codex" };
      if (!mockAccounts.some((a) => a.name === "pro")) mockAccounts = [...mockAccounts, account];
      return codexResult("Imported pro") as T;
    }
    case "codex_account_capture":
    case "codex_account_add": {
      const account: CodexAccount = {
        id: `acct-${mockAccounts.length + 1}`,
        name: String(args?.name ?? "account"),
        model: String(args?.model ?? ""),
        clashfastNode: args?.clashfastNode as ClashFastNodeBinding | undefined,
      };
      mockAccounts = [...mockAccounts, account];
      return codexResult(`Saved account ${account.name}`) as T;
    }
    case "codex_account_update": {
      mockAccounts = mockAccounts.map((a) =>
        a.id === args?.id
          ? {
              ...a,
              name: String(args?.name ?? a.name),
              model: String(args?.model ?? a.model),
              clashfastNode: args?.clashfastNode as
                | ClashFastNodeBinding
                | undefined,
            }
          : a,
      );
      return codexResult("Updated account") as T;
    }
    case "codex_account_delete":
      mockAccounts = mockAccounts.filter((a) => a.id !== args?.id);
      return codexResult("Deleted account") as T;
    case "antigravity_switch_state":
      return agyState() as T;
    case "antigravity_switch_select": {
      const id = String(args?.id ?? "");
      mockAgyLiveId = id;
      return agyResult(`已切换账号`) as T;
    }
    case "antigravity_account_capture":
    case "antigravity_account_add": {
      const account: AntigravityAccount = {
        id: `agy-${mockAgyAccounts.length + 1}`,
        name: String(args?.name ?? "account"),
        clashfastNode: args?.clashfastNode as ClashFastNodeBinding | undefined,
      };
      mockAgyAccounts = [...mockAgyAccounts, account];
      return agyResult(`已保存账号 ${account.name}`) as T;
    }
    case "antigravity_account_update": {
      mockAgyAccounts = mockAgyAccounts.map((a) =>
        a.id === args?.id
          ? {
              ...a,
              name: String(args?.name ?? a.name),
              clashfastNode: args?.clashfastNode as
                | ClashFastNodeBinding
                | undefined,
            }
          : a,
      );
      return agyResult("已更新账号") as T;
    }
    case "antigravity_account_delete":
      mockAgyAccounts = mockAgyAccounts.filter((a) => a.id !== args?.id);
      return agyResult("已删除账号") as T;
    case "set_codex_app_path":
      flags.codexAppPath = String(args?.path ?? "");
      return { ...flags } as T;
    case "codex_inject_restart":
      flags.codexInjectStatus = { ...flags.codexInjectStatus, running: true, attached: true };
      return { ...flags } as T;
    case "preview_session_delete":
      return sessionDeletePreview(args) as T;
    case "delete_session":
      return {
        preview: sessionDeletePreview(args),
        archivedFiles: 1,
        deletedFiles: 1,
        pendingFiles: 0,
      } satisfies SessionDeleteResult as T;
    case "get_tray_mode":
      return trayMode as T;
    case "set_tray_mode":
      trayMode = (args?.mode as string) ?? "cost";
      return undefined as T;
    case "show_main_window":
      return undefined as T;
    default:
      throw new Error(`mockInvoke: unhandled command ${cmd}`);
  }
}
