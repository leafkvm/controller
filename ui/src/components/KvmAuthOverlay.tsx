// Device-mode sign-in, shown over the video when the session has no
// usable access token.
//
// The protobuf server has no cookie session: /api/auth/password trades a
// password for a persistent bearer token, and /api/auth/manual asks for one
// without a password. Both answer with { token, tier }; the provider stores
// it and dials again.
//
// A device signs in by approval on its screen, by password, or either of
// the two, unless Open Access lets everyone in. GET /api/status (no token
// needed) says which; until it answers we show both:
// - Open Access: every request is granted at once; only the button that
//   signs in (on a click, never by itself);
// - passwords: the password form, which signs in at once;
// - approval: the request-approval button (while the screen is there to
//   approve); the request waits, maybe for minutes, with a Cancel;
// - both: the form, and the button as the other way;
// - neither: that no method is enabled, and where to enable one; or that
//   the screen is not there to approve.

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@components/Button";
import InputField, { FieldError } from "@components/InputField";
import FieldLabel from "@components/FieldLabel";
import { GridCard } from "@components/Card";
import ConnectionTransportSelector from "@/components/ConnectionTransportSelector";
import { AuthRateLimitError, type DeviceStatus } from "@/api/auth";
import { deviceStatus } from "@/api/index";
import { useKvmClientContext } from "@/providers/KvmClientContext";
import LogoLight from "@/assets/logo-light.svg";
import LogoDark from "@/assets/logo-dark.svg";

/** A sign-in waiting for the device screen, with its Cancel. */
function Waiting({ text, onCancel }: { text: string; onCancel: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center justify-between gap-3">
      <p role="status" className="text-sm text-slate-600 dark:text-slate-400">
        {text}
      </p>
      <Button size="XS" theme="light" onClick={onCancel} text={t("LoginLocal.Cancel")} />
    </div>
  );
}

export default function KvmAuthOverlay() {
  const { t } = useTranslation();
  const {
    baseUrl,
    authenticateWithPassword,
    requestManualApproval,
    cancelSignIn,
    manualApprovalPending,
  } = useKvmClientContext();

  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<DeviceStatus | null>(null);
  const [statusCheck, setStatusCheck] = useState(0);
  const [retryAt, setRetryAt] = useState<number | null>(null);
  const [retrySeconds, setRetrySeconds] = useState(0);

  // Until the device answers, both ways are offered.
  const openAccess = status?.openAccess === true;
  const passwordForm = !openAccess && (status?.passwordAuth ?? true);
  const manualButton = openAccess || (status?.manualAuth ?? true);
  // An older device does not say, and gets the plain message below.
  const noMethod =
    status?.openAccess === false && status.approval === false && !status.passwordAuth;
  const pending = busy || manualApprovalPending;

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
      .then(setStatus)
      .catch(() => undefined); // an unreachable device is the session's problem, not this form's
    return () => abort.abort();
  }, [baseUrl, statusCheck]);

  const submitPassword = async () => {
    if (pending || retrySeconds > 0) return;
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

  const requestManual = async () => {
    setError(null);
    const result = await requestManualApproval();
    setError(
      result instanceof AuthRateLimitError
        ? t("LoginLocal.RateLimited", { count: result.retryAfterSeconds })
        : result,
    );
  };

  const description = openAccess
    ? t("LoginLocal.OpenAccessDescription")
    : passwordForm
      ? t(manualButton ? "LoginLocal.DescriptionEitherWay" : "LoginLocal.Description")
      : manualButton
        ? t("LoginLocal.ApprovalDescription")
        : status?.approval
          ? t("LoginLocal.ScreenUnavailable")
          : t(noMethod ? "LoginLocal.NoMethodDescription" : "LoginLocal.NoSignInPossible");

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
            disabled={pending}
            httpsEnabled={status?.httpsEnabled ?? true}
          />

          <div className="border-t border-slate-200 dark:border-slate-700" />

          {noMethod && (
            <p role="alert" className="font-medium text-yellow-700 dark:text-yellow-300">
              {t("SettingsAccess.Authentication.NoMethod")}
            </p>
          )}

          <p className="whitespace-pre-line text-sm text-slate-600 dark:text-slate-400">
            {description}
          </p>

          {!passwordForm && !manualButton && (
            <Button
              size="MD"
              theme="light"
              fullWidth
              textAlign="center"
              onClick={() => setStatusCheck(check => check + 1)}
              text={t("Try again")}
            />
          )}

          {passwordForm && (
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
                    disabled={password === "" || pending || retrySeconds > 0}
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
            <Waiting
              text={
                openAccess ? t("LoginLocal.SigningIn") : t("LoginLocal.WaitingForDeviceApproval")
              }
              onCancel={cancelSignIn}
            />
          ) : (
            manualButton && (
              <Button
                size="MD"
                theme={passwordForm ? "light" : "primary"}
                fullWidth
                textAlign="center"
                disabled={busy}
                onClick={() => requestManual()}
                text={
                  openAccess
                    ? t("LoginLocal.SignIn")
                    : passwordForm
                      ? t("LoginLocal.ApproveOnDeviceInstead")
                      : t("LoginLocal.ApproveOnDevice")
                }
              />
            )
          )}
          {!passwordForm && error && (
            <p className="text-sm text-red-600 dark:text-red-400">{error}</p>
          )}
        </div>
      </GridCard>
    </div>
  );
}
