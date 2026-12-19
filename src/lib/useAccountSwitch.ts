import { useCallback, useEffect, useRef, useState } from "react";
import { useI18n } from "./i18n";

type AccountState = {
  pendingAccount: { id: string } | null;
  capturedAccount: { name: string } | null;
};
type SwitchResult<S> = { state: S; changed: boolean; message: string };

/** 两个面板共用请求顺序和错误恢复逻辑。进程启动失败时，磁盘上的登录可能已经改变。 */
export function useAccountSwitch<S extends AccountState>(
  read: () => Promise<S>,
  capturedKey: "codexSwitch.captured" | "antigravitySwitch.captured",
) {
  const { t } = useI18n();
  const [state, setState] = useState<S | null>(null);
  const [loadError, setLoadError] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);
  const writing = useRef(false);
  const sequence = useRef(0);

  const load = useCallback(async () => {
    if (writing.current) return;
    const request = ++sequence.current;
    try {
      const next = await read();
      if (request !== sequence.current) return;
      setState(next);
      setLoadError("");
      if (next.capturedAccount) {
        setMessage({ ok: true, text: t(capturedKey, { name: next.capturedAccount.name }) });
      }
    } catch (error) {
      if (request === sequence.current) setLoadError(String(error));
    }
  }, [read, t, capturedKey]);

  useEffect(() => {
    void load();
    return () => { sequence.current++; };
  }, [load]);

  useEffect(() => {
    if (!state?.pendingAccount || busy || loadError) return;
    const timer = setTimeout(load, 4000);
    return () => clearTimeout(timer);
  }, [state, busy, load, loadError]);

  const run = async (action: () => Promise<SwitchResult<S>>) => {
    if (writing.current) return false;
    writing.current = true;
    sequence.current++;
    setBusy(true);
    setMessage(null);
    try {
      const result = await action();
      setState(result.state);
      setLoadError("");
      setMessage({
        ok: true,
        text: result.changed ? result.message : t("codexSwitch.noChange"),
      });
      return true;
    } catch (error) {
      setMessage({ ok: false, text: String(error) });
      // 保留提交错误和输入。重查失败时隐藏过期的当前账号，提供显式重试。
      try {
        setState(await read());
        setLoadError("");
      } catch (refreshError) {
        setLoadError(String(refreshError));
      }
      return false;
    } finally {
      writing.current = false;
      setBusy(false);
    }
  };

  return { state, busy, message, setMessage, loadError, load, run };
}
