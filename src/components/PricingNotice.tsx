import { useState } from "react";
import { ChevronDown, Info, X } from "lucide-react";
import { useI18n } from "@/lib/i18n";
import { Button } from "@/components/ui/button";

const IGNORED_KEY = "tokbar-ignored-pricing-models";

function loadIgnored(): string[] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(IGNORED_KEY) ?? "[]");
    return Array.isArray(saved)
      ? [...new Set(saved.filter((m): m is string => typeof m === "string" && !!m))]
      : [];
  } catch {
    return [];
  }
}

export function usePricingNotices() {
  const [ignored, setIgnored] = useState(loadIgnored);
  const [saveFailed, setSaveFailed] = useState(false);
  function save(models: string[]) {
    try {
      localStorage.setItem(IGNORED_KEY, JSON.stringify(models));
      setIgnored(models);
      setSaveFailed(false);
    } catch {
      setSaveFailed(true);
    }
  }
  return {
    ignored,
    saveFailed,
    ignore: (models: string[]) => save([...new Set([...ignored, ...models])]),
    restore: (model?: string) => save(model ? ignored.filter((m) => m !== model) : []),
  };
}

export type PricingPreferences = ReturnType<typeof usePricingNotices>;

export function PricingNotice({
  models,
  preferences,
  openSettings,
}: {
  models: string[];
  preferences: PricingPreferences;
  openSettings: () => void;
}) {
  const { t } = useI18n();
  const pending = models.filter((model) => !preferences.ignored.includes(model));
  if (!pending.length) return null;
  return (
    <div className="relative mx-6 mt-3 rounded-xl bg-muted/50 text-xs text-muted-foreground">
      <details className="group">
        <summary className="mr-10 flex cursor-pointer list-none items-center gap-2 rounded-xl px-3 py-2.5 transition-colors hover:bg-muted/70 focus-visible:outline-2 focus-visible:outline-ring [&::-webkit-details-marker]:hidden">
          <Info className="h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400" />
          <span>{t("pricing.pending", { count: pending.length })}</span>
          <ChevronDown className="ml-auto h-3.5 w-3.5 transition-transform group-open:rotate-180" />
        </summary>
        <div className="max-h-[32vh] space-y-3 overflow-y-auto px-3 pb-3 pt-1">
          <p>{t("pricing.pendingHint")}</p>
          <div className="flex flex-wrap gap-1.5">
            {pending.map((model) => (
              <button
                key={model}
                className="flex max-w-full items-center gap-1.5 rounded-md bg-background/80 px-2 py-1 text-left hover:text-foreground focus-visible:outline-ring"
                title={t("pricing.ignoreModel", { model })}
                aria-label={t("pricing.ignoreModel", { model })}
                onClick={() => preferences.ignore([model])}
              >
                <span className="break-all font-mono text-[11px]">{model}</span>
                <X className="h-3 w-3 shrink-0" />
              </button>
            ))}
          </div>
          <Button variant="ghost" size="sm" className="h-7 px-2" onClick={openSettings}>
            {t("pricing.openSettings")}
          </Button>
        </div>
      </details>
      <Button
        variant="ghost"
        size="icon"
        className="absolute right-1 top-0.5 h-8 w-8"
        title={t("pricing.ignoreCurrent")}
        aria-label={t("pricing.ignoreCurrent")}
        onClick={() => preferences.ignore(pending)}
      >
        <X className="h-4 w-4" />
      </Button>
      {preferences.saveFailed && <p role="alert" className="px-3 pb-2 text-destructive">{t("pricing.saveFailed")}</p>}
    </div>
  );
}

export function IgnoredPricingModels({ preferences }: { preferences: PricingPreferences }) {
  const { t } = useI18n();
  const { ignored, restore, saveFailed } = preferences;
  if (!ignored.length) return null;
  return (
    <div className="space-y-2 border-t border-border pt-3 text-xs">
      <div className="flex items-center justify-between gap-2">
        <span>{t("pricing.ignored", { count: ignored.length })}</span>
        <Button variant="ghost" size="sm" onClick={() => restore()}>
          {t("pricing.restoreAll")}
        </Button>
      </div>
      <div className="flex flex-wrap gap-1.5">
        {ignored.map((model) => (
          <button
            key={model}
            className="flex max-w-full items-center gap-2 rounded-md bg-muted px-2 py-1.5 text-left hover:bg-accent focus-visible:outline-ring"
            aria-label={t("pricing.restoreModel", { model })}
            onClick={() => restore(model)}
          >
            <span className="break-all font-mono text-[11px]">{model}</span>
            <span className="shrink-0 text-primary">{t("pricing.restore")}</span>
          </button>
        ))}
      </div>
      {saveFailed && <p role="alert" className="text-destructive">{t("pricing.saveFailed")}</p>}
    </div>
  );
}
