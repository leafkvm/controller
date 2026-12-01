// Device-mode sign-in, shown over the video when the session has no
// usable access token.
//
// The protobuf server has no cookie session: /api/auth/password trades a
// password for a persistent bearer token, and /api/auth/manual parks
// until somebody at the device approves the request on its screen. Both
// answer with { token, tier }; the provider stores it and dials again.
//
// A freshly flashed device has no passwords at all, so the password form
// could not possibly succeed there. GET /api/status (no token needed)
// says which of the two paths are open; until it answers we show both,
// which is what the old behaviour was.

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@components/Button";
import InputField, { FieldError } from "@components/InputField";
import FieldLabel from "@components/FieldLabel";
import { GridCard } from "@components/Card";
import ConnectionTransportSelector from "@/components/ConnectionTransportSelector";
import { AuthRateLimitError } from "@/api/auth";
import { deviceStatus } from "@/api/index";
import { useKvmClientContext } from "@/providers/KvmClientContext";
import LogoLight from "@/assets/logo-light.svg";
import LogoDark from "@/assets/logo-dark.svg";

export default function KvmAuthOverlay() {
  const { t } = useTranslation();
  const {
    baseUrl,
    authenticateWithPassword,
    requestManualApproval,
    cancelManualApproval,
    manualApprovalPending,
  } = useKvmClientContext();

  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [passwordAuth, setPasswordAuth] = useState(true);
  const [httpsEnabled, setHttpsEnabled] = useState(true);
  const [retryAt, setRetryAt] = useState<number | null>(null);
  const [retrySeconds, setRetrySeconds] = useState(0);

  useEffect(() => {
    if (retryAt === null) return;
    const timer = setInterval(() => {
      const seconds = Math.max(0, Math.ceil((retryAt - Date.now()) / 1000));
      setRetrySeconds(seconds);
      if (seconds === 0) {
        clearInterval(timer);
        setRetryAt(null);
      }
    }, 250);
    return () => clearInterval(timer);
  }, [retryAt]);

  useEffect(() => {
    const abort = new AbortController();
    deviceStatus(baseUrl, abort.signal)
      .then(status => {
        setPasswordAuth(status.passwordAuth);
        setHttpsEnabled(status.httpsEnabled);
      })
      .catch(() => undefined); // an unreachable device is the session's problem, not this form's
    return () => abort.abort();
  }, [baseUrl]);

  const submitPassword = async () => {
    if (busy || retrySeconds > 0 || manualApprovalPending) return;
    setBusy(true);
    setError(null);
    try {
      const result = await authenticateWithPassword(password);
      if (result instanceof AuthRateLimitError) {
        setRetrySeconds(result.retryAfterSeconds);
        setRetryAt(Date.now() + result.retryAfterSeconds * 1000);
      } else {
        setError(result);
      }
    } finally {
      setBusy(false);
    }
  };

  const toggleManual = async () => {
    if (manualApprovalPending) {
      cancelManualApproval();
      return;
    }
    setError(null);
    const result = await requestManualApproval();
    setError(
      result instanceof AuthRateLimitError
        ? t("LoginLocal.RateLimited", { count: result.retryAfterSeconds })
        : result,
    );
  };

  return (
    <div className="pointer-events-auto flex h-full w-full items-center justify-center p-2 sm:p-4">
      <GridCard cardClassName="max-h-full w-full max-w-xl outline-hidden!">
        <div className="space-y-4 rounded-md border border-slate-800/30 px-5 py-5 dark:border-slate-300/20">
          <div className="flex justify-center">
            <img src={LogoLight} alt="" className="h-9 dark:hidden" />
            <img src={LogoDark} alt="" className="hidden h-9 dark:block" />
          </div>
          <h2 className="text-center text-lg font-bold text-black dark:text-white">
            {t("LoginLocal.Title")}
          </h2>

          <ConnectionTransportSelector
            disabled={busy || manualApprovalPending}
            httpsEnabled={httpsEnabled}
          />

          <div className="border-t border-slate-200 dark:border-slate-700" />

          <p className="whitespace-pre-line text-sm text-slate-600 dark:text-slate-400">
            {passwordAuth ? t("LoginLocal.Description") : t("LoginLocal.NoPasswordDescription")}
          </p>

          {passwordAuth && (
            <form
              className="space-y-3"
              onSubmit={event => {
                event.preventDefault();
                void submitPassword();
              }}
            >
              <div className="space-y-1">
                <FieldLabel label={t("LoginLocal.PasswordLabel")} id="kvm-password" />
                <div className="flex gap-2">
                  <div className="min-w-0 flex-1">
                    <InputField
                      id="kvm-password"
                      type="password"
                      autoComplete="current-password"
                      placeholder={t("LoginLocal.PasswordPlaceholder")}
                      value={password}
                      autoFocus
                      onChange={event => setPassword(event.target.value)}
                    />
                  </div>
                  <Button
                    type="submit"
                    size="MD"
                    theme="primary"
                    textAlign="center"
                    loading={busy}
                    disabled={password === "" || busy || retrySeconds > 0 || manualApprovalPending}
                    text={t("LoginLocal.LogIn")}
                  />
                </div>
                {error && <FieldError error={error} />}
              </div>
              {retrySeconds > 0 && (
                <p role="status" className="text-sm text-amber-700 dark:text-amber-300">
                  {t("LoginLocal.RateLimited", { count: retrySeconds })}
                </p>
              )}
            </form>
          )}

          {manualApprovalPending ? (
            <div className="flex items-center justify-between gap-3">
              <p className="text-sm text-slate-600 dark:text-slate-400">
                {t("LoginLocal.WaitingForDeviceApproval")}
              </p>
              <Button
                size="XS"
                theme="light"
                onClick={() => toggleManual()}
                text={t("LoginLocal.Cancel")}
              />
            </div>
          ) : (
            <Button
              size="MD"
              theme={passwordAuth ? "light" : "primary"}
              fullWidth
              textAlign="center"
              onClick={() => toggleManual()}
              text={
                passwordAuth
                  ? t("LoginLocal.ApproveOnDeviceInstead")
                  : t("LoginLocal.ApproveOnDevice")
              }
            />
          )}
          {!passwordAuth && error && (
            <p className="text-sm text-red-600 dark:text-red-400">{error}</p>
          )}
        </div>
      </GridCard>
    </div>
  );
}
