import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { IN_TAURI, type CostMode } from "@/lib/api";
import { useI18n } from "@/lib/i18n";

/** Explain provenance without converting API dollars into subscription credits. */
export function BillingNotice({ mode }: { mode: CostMode }) {
  const { t } = useI18n();
  const [failed, setFailed] = useState(false);
  const links = [
    ["https://chatgpt.com/codex/settings/usage", t("billing.officialUsage")],
    ["https://learn.chatgpt.com/docs/pricing", t("billing.officialRules")],
  ];
  return (
    <aside className="mb-4 rounded-lg border border-border bg-card px-4 py-3 text-sm" aria-label={t("billing.title")}>
      <p className="font-medium">{t("billing.title")}</p>
      <p className="mt-1 text-muted-foreground">{t(`billing.${mode}`)}</p>
      <details className="mt-2 text-xs text-muted-foreground">
        <summary className="w-fit cursor-pointer rounded-sm py-1 focus-visible:outline-2 focus-visible:outline-ring">{t("billing.subscription")}</summary>
        <p className="mt-1 leading-relaxed">{t("billing.subscriptionHint")}</p>
        <nav className="mt-2 flex flex-wrap gap-x-4 gap-y-2">
          {links.map(([url, label]) => (
            <a key={url} href={url} target="_blank" rel="noreferrer" className="rounded-sm py-1 underline underline-offset-4 focus-visible:outline-2 focus-visible:outline-ring"
              onClick={(event) => {
                if (!IN_TAURI) return;
                event.preventDefault();
                setFailed(false);
                void openUrl(url).catch(() => setFailed(true));
              }}>{label}</a>
          ))}
        </nav>
        {failed && <p role="alert" className="mt-2 text-destructive">{t("billing.openFailed")}</p>}
      </details>
    </aside>
  );
}
