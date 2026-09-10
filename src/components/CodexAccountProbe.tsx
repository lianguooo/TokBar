import { LoaderCircle, RefreshCw, Send } from "lucide-react";
import { type CodexProbeState } from "@/lib/api";
import { useI18n } from "@/lib/i18n";
import { Button } from "@/components/ui/button";

export function CodexAccountProbe({ value, busy, disabled, onAction }: {
  value?: CodexProbeState;
  busy: boolean;
  disabled: boolean;
  onAction: (action: "test" | "refresh" | "enable", enabled?: boolean) => void;
}) {
  const { t } = useI18n();
  const date = (timestamp: number) => new Date(timestamp * 1000).toLocaleString();
  return (
    <div className="space-y-2 border-t border-border px-3 py-3 text-xs" aria-busy={busy}>
      <div className="flex flex-wrap items-center gap-3">
        <Button size="sm" variant="outline" disabled={disabled} onClick={() => onAction("test")}>
          {busy ? <LoaderCircle aria-hidden="true" className="mr-1 h-3.5 w-3.5 animate-spin motion-reduce:animate-none" /> : <Send aria-hidden="true" className="mr-1 h-3.5 w-3.5" />}
          {busy ? t("codexProbe.running") : t("codexProbe.test")}
        </Button>
        <Button size="sm" variant="ghost" disabled={disabled} onClick={() => onAction("refresh")}>
          <RefreshCw aria-hidden="true" className="mr-1 h-3.5 w-3.5" />{t("codexProbe.refresh")}
        </Button>
        <label className="flex cursor-pointer items-center gap-2 py-2">
          <input type="checkbox" className="accent-primary" checked={value?.enabled ?? false}
            disabled={disabled} onChange={(event) => onAction("enable", event.target.checked)} />
          {t("codexProbe.auto")}
        </label>
      </div>
      <p className="text-muted-foreground">{t("codexProbe.hint")}</p>
      {!value?.quota && <p className="text-muted-foreground">{t("codexProbe.noQuota")}</p>}
      {value?.quota && <p className="text-muted-foreground">{t("codexProbe.source")}</p>}
      {value?.quota && value.error && <p className="text-muted-foreground">{t("codexProbe.previous")}</p>}
      {value?.quota && [value.quota.primary, value.quota.secondary].some((w) => w?.resetAt && w.resetAt * 1000 <= Date.now()) && (
        <p className="text-muted-foreground">{t("codexProbe.expired")}</p>
      )}
      {value?.quota && (
        <div className="flex flex-wrap gap-x-4 gap-y-1 text-muted-foreground">
          <span>{t("codexProbe.primary", { n: Number(value.quota.primary.remainingPercent.toFixed(1)) })}</span>
          {value.quota.secondary && <span>{t(value.quota.secondary.windowSeconds === 604800 ? "codexProbe.secondary" : "codexProbe.otherWindow", { n: Number(value.quota.secondary.remainingPercent.toFixed(1)) })}</span>}
          {value.quota.primary.resetAt && <span>{t("codexProbe.reset", { time: date(value.quota.primary.resetAt) })}</span>}
          {value.quota.secondary?.resetAt && <span>{t("codexProbe.secondaryReset", { time: date(value.quota.secondary.resetAt) })}</span>}
          {value.checkedAt && <span>{t("codexProbe.checked", { time: date(value.checkedAt) })}</span>}
        </div>
      )}
      {value?.enabled && value.nextRunAt && <p>{t("codexProbe.next", { time: date(value.nextRunAt) })}</p>}
      <div role="status" aria-live="polite" className={value?.error ? "text-destructive break-words" : "text-muted-foreground"}>
        {value?.error || (value?.status === "success" ? t("codexProbe.success")
          : value?.status === "skipped" ? t("codexProbe.skipped")
          : value?.status === "ready" ? t("codexProbe.ready")
          : value?.status === "interrupted" ? t("codexProbe.interrupted") : null)}
        {value?.attemptedAt && <span className="ml-2">{t("codexProbe.attempted", { time: date(value.attemptedAt) })}</span>}
      </div>
    </div>
  );
}
