import { useCallback, useEffect, useMemo, useState } from "react";
import { RefreshCw } from "lucide-react";
import {
  api,
  EMPTY_CLASHFAST_NODE,
  type ClashFastCatalog,
  type ClashFastNode,
  type ClashFastNodeBinding,
} from "@/lib/api";
import { useI18n } from "@/lib/i18n";
import { cn } from "@/lib/utils";

interface ClashFastNodeSelectProps {
  /** 当前已选节点（nodeId 为空表示不指定节点） */
  value: ClashFastNodeBinding;
  /** 是否禁用交互 */
  disabled?: boolean;
  /** 选中变更回调 */
  onChange: (next: ClashFastNodeBinding) => void;
}

/**
 * 复用型 ClashFast 节点选择器：直接读取运行中 ClashFast 内核的 nodesV3 列表，
 * 支持搜索筛选、手动刷新与清空（不指定节点）。
 */
export function ClashFastNodeSelect({
  value,
  disabled,
  onChange,
}: ClashFastNodeSelectProps) {
  const { t } = useI18n();
  const [catalog, setCatalog] = useState<ClashFastCatalog | null>(null);
  const [loading, setLoading] = useState(false);
  const [query, setQuery] = useState("");

  /** 拉取 ClashFast 运行中内核的最新节点列表 */
  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const next = await api.clashfastNodes();
      setCatalog(next);
    } catch (error) {
      setCatalog({
        ready: false,
        revision: "",
        nodes: [],
        error: String(error),
      });
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  /** 标记同名同来源的节点，拼接短摘要以防选项歧义（与 clashfastplugin 一致） */
  const duplicateKeys = useMemo(() => {
    const seen = new Set<string>();
    const dup = new Set<string>();
    for (const node of catalog?.nodes ?? []) {
      const key = `${node.name}\n${node.source}`;
      if (seen.has(key)) dup.add(key);
      seen.add(key);
    }
    return dup;
  }, [catalog]);

  /** 按关键词筛选可见节点列表 */
  const visibleNodes = useMemo(() => {
    const nodes = catalog?.nodes ?? [];
    const term = query.trim().toLowerCase();
    if (!term) return nodes;
    return nodes.filter((node) =>
      `${node.name} ${node.source}`.toLowerCase().includes(term),
    );
  }, [catalog, query]);

  /** 格式化单个节点下拉展示标签 */
  const formatNodeLabel = (node: ClashFastNode) => {
    const key = `${node.name}\n${node.source}`;
    const source = duplicateKeys.has(key)
      ? `${node.source} · ${node.id.slice(0, 6)}…${node.id.slice(-6)}`
      : node.source;
    return source ? `${node.name} (${source})` : node.name;
  };

  const selectedId = value.nodeId.trim();
  const selectedInVisible =
    !selectedId || visibleNodes.some((node) => node.id === selectedId);

  /** 处理下拉选择变更，转换为规范的 ClashFastNodeBinding */
  const handleSelectChange = (nextId: string) => {
    if (!nextId) {
      onChange({ ...EMPTY_CLASHFAST_NODE });
      return;
    }
    const matched = catalog?.nodes.find((node) => node.id === nextId);
    if (matched) {
      onChange({
        nodeId: matched.id,
        nodeName: matched.name,
        nodeSource: matched.source,
      });
      return;
    }
    // 保留离线状态下已绑定的历史节点信息，避免仅修改名称时丢失原绑定。
    if (nextId === selectedId) {
      onChange(value);
    }
  };

  const field =
    "w-full rounded-lg border border-border bg-background px-3 py-2 text-sm outline-none focus:border-primary disabled:opacity-50";

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs text-muted-foreground">
          {t("clashfast.node")}
        </span>
        <button
          type="button"
          onClick={() => void refresh()}
          disabled={disabled || loading}
          className="inline-flex items-center gap-1 text-xs text-muted-foreground transition-colors hover:text-foreground disabled:opacity-50"
        >
          <RefreshCw
            className={cn("h-3 w-3", loading && "animate-spin")}
            aria-hidden="true"
          />
          {t("clashfast.refresh")}
        </button>
      </div>

      {((catalog?.nodes.length ?? 0) > 5 || query) && (
        <input
          type="search"
          className={field}
          placeholder={t("clashfast.search")}
          value={query}
          disabled={disabled}
          onChange={(event) => setQuery(event.target.value)}
        />
      )}

      <select
        className={field}
        value={selectedId}
        disabled={disabled}
        onChange={(event) => handleSelectChange(event.target.value)}
      >
        <option value="">{t("clashfast.none")}</option>
        {selectedId && !selectedInVisible && (
          <option value={selectedId}>
            {value.nodeName
              ? value.nodeSource
                ? `${value.nodeName} (${value.nodeSource})`
                : value.nodeName
              : selectedId.slice(0, 12)}
          </option>
        )}
        {visibleNodes.map((node) => (
          <option key={node.id} value={node.id}>
            {formatNodeLabel(node)}
          </option>
        ))}
      </select>

      {catalog && !catalog.ready && (
        <p className="text-xs text-muted-foreground">
          {catalog.error || t("clashfast.unavailable")}
        </p>
      )}
    </div>
  );
}
