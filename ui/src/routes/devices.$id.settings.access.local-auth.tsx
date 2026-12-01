import { useState, useEffect } from "react";
import { useLocation } from "react-router";
import { useTranslation } from "react-i18next";

import type { TierName } from "@/lib/accessTiers";
import { Button } from "@components/Button";
import { InputFieldWithLabel } from "@/components/InputField";
import { request } from "@/hooks/useKvmClient";
import notifications from "@/notifications";
import { useLocalAuthModalStore } from "@/hooks/stores";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";

// Per-tier password management over `Request.set_auth_password`: password
// present = set/replace, absent = remove. The server never verifies a
// "current password" — reaching this page already required a full-tier
// token — so the forms only ask for the new password. Which tiers have a
// password comes back as the auth_passwords_state property push.

export default function SecurityAccessLocalAuthRoute() {
  const { setModalView } = useLocalAuthModalStore();
  const { navigateTo } = useDeviceUiNavigation();
  const location = useLocation();
  const init = location.state?.init;
  const tier: TierName | undefined = location.state?.tier;

  useEffect(() => {
    if (!init || !tier) {
      navigateTo("..");
    } else {
      setModalView(init);
    }
  }, [init, tier, navigateTo, setModalView]);

  {
    /* TODO: Migrate to using URLs instead of the global state. To simplify the refactoring, we'll keep the global state for now. */
  }
  if (!tier) return null;
  return <Dialog tier={tier} onClose={() => navigateTo("..")} />;
}

export function Dialog({ tier, onClose }: { tier: TierName; onClose: () => void }) {
  const { modalView } = useLocalAuthModalStore();
  const [error, setError] = useState<string | null>(null);
  // Hashing the password on the device takes a few seconds, so the submit
  // button spins until the request comes back.
  const [isLoading, setIsLoading] = useState(false);
  const { t } = useTranslation();
  const tierLabel = t(`SettingsAccess.Passwords.${tier}.Title`);

  const handleSetPassword = async (password: string, confirmPassword: string) => {
    if (password === "") {
      setError(t("SettingsAccessLocalAuth.Errors.EnterPassword"));
      return;
    }
    if (password !== confirmPassword) {
      setError(t("SettingsAccessLocalAuth.Errors.PasswordsDoNotMatch"));
      return;
    }
    setError(null);
    setIsLoading(true);
    // The modal shows a failure.
    const outcome = await request(
      { case: "setAuthPassword", value: { tier, password } },
      { quiet: true },
    );
    setIsLoading(false);
    if (outcome.ok) {
      notifications.success(
        modalView === "updatePassword"
          ? t("SettingsAccessLocalAuth.Update.Success", { tier: tierLabel })
          : t("SettingsAccessLocalAuth.Create.Success", { tier: tierLabel }),
      );
      onClose();
    } else {
      setError(outcome.error);
    }
  };

  const handleDeletePassword = async () => {
    // No password field: absent = remove this tier's password.
    setError(null);
    setIsLoading(true);
    const outcome = await request({ case: "setAuthPassword", value: { tier } }, { quiet: true });
    setIsLoading(false);
    if (outcome.ok) {
      notifications.success(t("SettingsAccessLocalAuth.Delete.Success", { tier: tierLabel }));
      onClose();
    } else {
      setError(outcome.error);
    }
  };

  return (
    <div>
      <div>
        {modalView === "createPassword" && (
          <PasswordFormModal
            title={t("SettingsAccessLocalAuth.Create.Title", { tier: tierLabel })}
            description={t("SettingsAccessLocalAuth.Create.Description", { tier: tierLabel })}
            submitText={t("SettingsAccessLocalAuth.Create.Submit")}
            onSubmit={(password, confirm) => void handleSetPassword(password, confirm)}
            onCancel={onClose}
            error={error}
            loading={isLoading}
          />
        )}

        {modalView === "updatePassword" && (
          <PasswordFormModal
            title={t("SettingsAccessLocalAuth.Update.Title", { tier: tierLabel })}
            description={t("SettingsAccessLocalAuth.Update.Description", { tier: tierLabel })}
            submitText={t("SettingsAccessLocalAuth.Update.Submit")}
            onSubmit={(password, confirm) => void handleSetPassword(password, confirm)}
            onCancel={onClose}
            error={error}
            loading={isLoading}
          />
        )}

        {modalView === "deletePassword" && (
          <DeletePasswordModal
            tierLabel={tierLabel}
            onDeletePassword={() => void handleDeletePassword()}
            onCancel={onClose}
            error={error}
            loading={isLoading}
          />
        )}
      </div>
    </div>
  );
}

function PasswordFormModal({
  title,
  description,
  submitText,
  onSubmit,
  onCancel,
  error,
  loading,
}: {
  title: string;
  description: string;
  submitText: string;
  onSubmit: (password: string, confirmPassword: string) => void;
  onCancel: () => void;
  error: string | null;
  loading: boolean;
}) {
  const { t } = useTranslation();
  const [password, setPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");

  return (
    <div className="flex flex-col items-start justify-start space-y-4 text-left">
      <form
        className="space-y-4"
        onSubmit={e => {
          e.preventDefault();
        }}
      >
        <div>
          <h2 className="text-lg font-semibold dark:text-white">{title}</h2>
          <p className="text-sm text-slate-600 dark:text-slate-400">{description}</p>
        </div>
        <InputFieldWithLabel
          label={t("SettingsAccessLocalAuth.Form.NewPasswordLabel")}
          type="password"
          placeholder={t("SettingsAccessLocalAuth.Form.NewPasswordPlaceholder")}
          value={password}
          autoFocus
          onChange={e => setPassword(e.target.value)}
        />
        <InputFieldWithLabel
          label={t("SettingsAccessLocalAuth.Form.ConfirmPasswordLabel")}
          type="password"
          placeholder={t("SettingsAccessLocalAuth.Form.ConfirmPasswordPlaceholder")}
          value={confirmPassword}
          onChange={e => setConfirmPassword(e.target.value)}
        />

        <div className="flex gap-x-2">
          <Button
            size="SM"
            theme="primary"
            text={submitText}
            loading={loading}
            onClick={() => onSubmit(password, confirmPassword)}
          />
          <Button
            size="SM"
            theme="light"
            text={t("SettingsAccessLocalAuth.Form.Cancel")}
            disabled={loading}
            onClick={onCancel}
          />
        </div>
        {error && <p className="text-sm text-red-500">{error}</p>}
      </form>
    </div>
  );
}

function DeletePasswordModal({
  tierLabel,
  onDeletePassword,
  onCancel,
  error,
  loading,
}: {
  tierLabel: string;
  onDeletePassword: () => void;
  onCancel: () => void;
  error: string | null;
  loading: boolean;
}) {
  const { t } = useTranslation();

  return (
    <div className="flex flex-col items-start justify-start space-y-4 text-left">
      <div className="space-y-4">
        <div>
          <h2 className="text-lg font-semibold dark:text-white">
            {t("SettingsAccessLocalAuth.Delete.Title", { tier: tierLabel })}
          </h2>
          <p className="text-sm text-slate-600 dark:text-slate-400">
            {t("SettingsAccessLocalAuth.Delete.Description", { tier: tierLabel })}
          </p>
        </div>
        <div className="flex gap-x-2">
          <Button
            size="SM"
            theme="danger"
            text={t("SettingsAccessLocalAuth.Delete.Submit")}
            loading={loading}
            onClick={onDeletePassword}
          />
          <Button
            size="SM"
            theme="light"
            text={t("SettingsAccessLocalAuth.Form.Cancel")}
            disabled={loading}
            onClick={onCancel}
          />
        </div>
        {error && <p className="text-sm text-red-500">{error}</p>}
      </div>
    </div>
  );
}
