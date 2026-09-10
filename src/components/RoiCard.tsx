import { TrendingUp } from "lucide-react";
import type { AgentBreakdown } from "@/lib/api";
import { agentLabel, formatCost } from "@/lib/format";
import { useI18n } from "@/lib/i18n";
import { useSubscriptions } from "@/lib/subscriptions";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { BrandIcon, subscriptionBrand } from "@/components/BrandIcon";

/** Compare local API-equivalent usage with manually configured fees.
 * Logs identify agents, not which subscription seat paid for a request. */
export function RoiCard({ monthByAgent }: { monthByAgent: AgentBreakdown[] | null }) {
  const { t, lang } = useI18n();
  const { subscriptions } = useSubscriptions();
  if (subscriptions.length === 0) return null;
  const covered = new Set(subscriptions.flatMap((s) => s.agents));
  const totalApi = monthByAgent?.reduce((sum, a) => sum + (covered.has(a.agent) ? a.cost : 0), 0) ?? null;
  const totalFee = subscriptions.reduce((sum, s) => sum + s.monthlyUsd, 0);
  return (
    <Card>
      <CardHeader className="flex-row flex-wrap items-center justify-between gap-2 space-y-0">
        <CardTitle className="flex items-center gap-2">
          <TrendingUp aria-hidden="true" className="h-4 w-4 text-primary" />{t("roi.title")}
        </CardTitle>
        <span className="text-xs text-muted-foreground">{t("roi.subtitle")}</span>
      </CardHeader>
      <CardContent className="space-y-4">
        <div className="grid grid-cols-2 gap-4">
          <div>
            <div className="text-2xl font-bold tabular-nums text-primary">{totalApi === null ? "—" : formatCost(totalApi)}</div>
            <p className="mt-1 text-xs text-muted-foreground">{t("roi.apiValue")}</p>
          </div>
          <div>
            <div className="text-2xl font-semibold tabular-nums">{formatCost(totalFee)}</div>
            <p className="mt-1 text-xs text-muted-foreground">{t("roi.youPay")}</p>
          </div>
        </div>
        {totalApi !== null && totalFee > 0 && <p className="text-xs text-muted-foreground">{t("roi.multiple", { x: (totalApi / totalFee).toFixed(1) })}</p>}
        <div className="space-y-2">
          {subscriptions.map((s) => {
            const brand = subscriptionBrand(s);
            return (
              <div key={s.id} className="flex flex-wrap items-center justify-between gap-2 text-sm">
                <span className="flex min-w-0 items-center gap-1.5">
                  {brand && <BrandIcon brand={brand} className="h-3.5 w-3.5 shrink-0 text-foreground" />}
                  <span className="truncate font-medium">{s.name || t("roi.untitled")}</span>
                  <span className="text-xs text-muted-foreground">{s.agents.map(agentLabel).join(lang === "zh" ? "、" : ", ")}</span>
                </span>
                <span className="shrink-0 tabular-nums text-muted-foreground">{formatCost(s.monthlyUsd)}{t("settings.sub.perMonth")}</span>
              </div>
            );
          })}
        </div>
        <p className="text-xs text-muted-foreground">{t("roi.hint")}</p>
      </CardContent>
    </Card>
  );
}
