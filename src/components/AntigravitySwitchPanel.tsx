import { useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Check,
  LoaderCircle,
  Pencil,
  Trash2,
  UserPlus,
} from "lucide-react";
import {
  api,
  EMPTY_CLASHFAST_NODE,
  type AntigravitySwitchResult,
  type ClashFastNodeBinding,
} from "@/lib/api";
import { useI18n } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { useAccountSwitch } from "@/lib/useAccountSwitch";
import { ClashFastNodeSelect } from "@/components/ClashFastNodeSelect";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";

type FormState =
  | {
      kind: "account";
      id: string;
      name: string;
      clashfastNode: ClashFastNodeBinding;
    }
  | {
      kind: "addAccount";
      name: string;
      currentAccountName: string;
      clashfastNode: ClashFastNodeBinding;
    }
  | {
      kind: "captureAccount";
      name: string;
      clashfastNode: ClashFastNodeBinding;
    };

/**
 * Antigravity 账号切换面板（极简版）：仅保留添加、修改、删除、切换账号及可选 ClashFast 节点。
 */
export function AntigravitySwitchPanel() {
  const { t } = useI18n();
  const { state, busy, message, loadError, load, run: mutate } =
    useAccountSwitch(api.antigravitySwitchState, "antigravitySwitch.captured");
  const [form, setForm] = useState<FormState | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const disarmTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(
    () => () => {
      if (disarmTimer.current) clearTimeout(disarmTimer.current);
    },
    [],
  );

  /** 二次确认删除防误触（3 秒后自动复位） */
  const armDelete = (id: string) => {
    setConfirmDelete(id);
    if (disarmTimer.current) clearTimeout(disarmTimer.current);
    disarmTimer.current = setTimeout(() => setConfirmDelete(null), 3000);
  };

  const run = async (action: () => Promise<AntigravitySwitchResult>) => {
    if (await mutate(action)) {
      setForm(null);
      setConfirmDelete(null);
    }
  };

  /** 提交添加/收录/编辑表单 */
  const submitForm = () => {
    if (!form) return;
    if (form.kind === "account") {
      return run(() =>
        api.antigravityAccountUpdate({
          id: form.id,
          name: form.name,
          clashfastNode: form.clashfastNode,
        }),
      );
    }
    if (form.kind === "captureAccount") {
      return run(() =>
        api.antigravityAccountCapture(form.name, form.clashfastNode),
      );
    }
    return run(() =>
      api.antigravityAccountAdd({
        name: form.name,
        currentAccountName: form.currentAccountName,
        clashfastNode: form.clashfastNode,
      }),
    );
  };

  if (loadError) {
    return (
      <div className="space-y-2 text-xs text-destructive">
        {message && !message.ok && <p>{message.text}</p>}
        <p>{t("antigravitySwitch.loadFailed")}: {loadError}</p>
        <Button variant="outline" size="sm" onClick={() => void load()}>
          {t("common.retry")}
        </Button>
      </div>
    );
  }

  if (!state) {
    return (
      <p className="text-xs text-muted-foreground">
        {t("codexSwitch.working")}
      </p>
    );
  }

  const field =
    "w-full rounded-lg border border-border bg-transparent px-3 py-2 text-sm outline-none focus:border-primary";

  return (
    <div className="space-y-3">
      {state.requiresCurrentAccountName && form?.kind !== "captureAccount" && (
        <Button
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={() =>
            setForm({
              kind: "captureAccount",
              name: "",
              clashfastNode: { ...EMPTY_CLASHFAST_NODE },
            })
          }
        >
          {t("antigravitySwitch.saveCurrent")}
        </Button>
      )}

      <div className="space-y-2">
        {state.accounts.map((account) => {
          const isCurrent = state.currentAccountId === account.id;
          const isSignedIn = state.liveAccountId === account.id;
          const boundNode = account.clashfastNode?.nodeId
            ? account.clashfastNode.nodeName ||
              account.clashfastNode.nodeId.slice(0, 8)
            : "";

          return (
            <div
              key={account.id}
              className="flex items-center justify-between gap-3 rounded-lg border border-border p-3"
            >
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <span className="truncate text-sm font-medium">
                  {account.name}
                </span>
                {isCurrent && (
                  <Badge variant="success">{t("codexSwitch.current")}</Badge>
                )}
                {boundNode && <Badge variant="outline">{boundNode}</Badge>}
              </div>
              <div className="flex shrink-0 items-center gap-1">
                <Button
                  size="sm"
                  variant="outline"
                  disabled={busy || (isCurrent && !account.clashfastNode?.nodeId)}
                  onClick={() =>
                    run(() => api.antigravitySwitchSelect(account.id))
                  }
                >
                  {t(isCurrent && account.clashfastNode?.nodeId ? "codexSwitch.relaunch" : "codexSwitch.use")}
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  onClick={() =>
                    setForm({
                      kind: "account",
                      id: account.id,
                      name: account.name,
                      clashfastNode: account.clashfastNode
                        ? { ...account.clashfastNode }
                        : { ...EMPTY_CLASHFAST_NODE },
                    })
                  }
                  title={t("codexSwitch.edit")}
                >
                  <Pencil className="h-3.5 w-3.5" />
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy || isSignedIn}
                  onClick={() =>
                    confirmDelete === account.id
                      ? run(() => api.antigravityAccountDelete(account.id))
                      : armDelete(account.id)
                  }
                  className={cn(
                    confirmDelete === account.id && "text-destructive",
                  )}
                  title={t("codexSwitch.delete")}
                >
                  {confirmDelete === account.id ? (
                    <span className="text-xs">
                      {t("codexSwitch.confirmDelete")}
                    </span>
                  ) : (
                    <Trash2 className="h-3.5 w-3.5" />
                  )}
                </Button>
              </div>
            </div>
          );
        })}

        {state.pendingAccount && (
          <div className="flex items-center justify-between gap-3 rounded-lg border border-border p-3">
            <div className="flex min-w-0 flex-wrap items-center gap-2">
              <span className="truncate text-sm font-medium">
                {t("antigravitySwitch.pending", {
                  name: state.pendingAccount.name,
                })}
              </span>
              <Badge variant="warning">{t("codexSwitch.working")}</Badge>
              {state.pendingAccount.clashfastNode?.nodeId && (
                <Badge variant="outline">
                  {state.pendingAccount.clashfastNode.nodeName ||
                    state.pendingAccount.clashfastNode.nodeId.slice(0, 8)}
                </Badge>
              )}
            </div>
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              onClick={() =>
                run(() =>
                  api.antigravityAccountDelete(state.pendingAccount!.id),
                )
              }
            >
              {t("codexSwitch.cancel")}
            </Button>
          </div>
        )}

        <Button
          size="sm"
          variant="ghost"
          className="w-full justify-start"
          disabled={busy || !!state.pendingAccount}
          onClick={() =>
            setForm({
              kind: "addAccount",
              name: "",
              currentAccountName: "",
              clashfastNode: { ...EMPTY_CLASHFAST_NODE },
            })
          }
        >
          <UserPlus className="h-3.5 w-3.5" />
          {t("antigravitySwitch.addAccount")}
        </Button>
      </div>

      {form && (
        <form
          className="space-y-3 rounded-lg border border-border p-3"
          onSubmit={(event) => {
            event.preventDefault();
            void submitForm();
          }}
        >
          <label className="block space-y-1">
            <span className="text-xs text-muted-foreground">
              {t("antigravitySwitch.name")}
            </span>
            <input
              className={field}
              value={form.name}
              autoFocus
              onChange={(event) =>
                setForm({ ...form, name: event.target.value })
              }
            />
          </label>

          {form.kind === "addAccount" && state.requiresCurrentAccountName && (
            <label className="block space-y-1">
              <span className="text-xs text-muted-foreground">
                {t("antigravitySwitch.currentAccountName")}
              </span>
              <input
                className={field}
                value={form.currentAccountName}
                onChange={(event) =>
                  setForm({ ...form, currentAccountName: event.target.value })
                }
              />
            </label>
          )}

          <ClashFastNodeSelect
            value={form.clashfastNode}
            disabled={busy}
            onChange={(clashfastNode) => setForm({ ...form, clashfastNode })}
          />

          <div className="flex justify-end gap-2">
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => setForm(null)}
              disabled={busy}
            >
              {t("codexSwitch.cancel")}
            </Button>
            <Button
              type="submit"
              size="sm"
              disabled={busy || !form.name.trim()}
            >
              {busy && <LoaderCircle className="h-3.5 w-3.5 animate-spin" />}
              {t("codexSwitch.save")}
            </Button>
          </div>
        </form>
      )}

      {message && (
        <p
          className={cn(
            "flex items-center gap-1.5 text-xs",
            message.ok ? "text-emerald-500" : "text-destructive",
          )}
        >
          {message.ok ? (
            <Check className="h-3.5 w-3.5" />
          ) : (
            <AlertTriangle className="h-3.5 w-3.5" />
          )}
          {message.text}
        </p>
      )}
    </div>
  );
}
