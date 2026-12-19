// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

import { useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { Button } from "@/components/Button";
import { InputFieldWithLabel } from "@/components/InputField";
import Modal, { ModalCloseButton } from "@/components/Modal";
import { request } from "@/hooks/useKvmClient";
import type { TierName } from "@/lib/accessTiers";

interface AuthPasswordDialogProps {
  open: boolean;
  tier: TierName;
  /** The tier has a password, to change. */
  hasPassword: boolean;
  onClose: () => void;
}

/**
 * Sets or changes the password of one access tier
 * (`Request.set_auth_password`). Which tiers have one comes back as the
 * auth_passwords_state property.
 */
export function AuthPasswordDialog({ open, onClose, ...form }: AuthPasswordDialogProps) {
  // Hashing a password takes the device a moment: the dialog stays until it
  // answers, to show a failure.
  const [saving, setSaving] = useState(false);
  const close = () => {
    if (!saving) onClose();
  };

  return (
    <Modal open={open} onClose={close}>
      <div className="mx-auto max-w-md px-4">
        <div className="pointer-events-auto relative w-full rounded-lg bg-white p-6 text-left shadow-xl dark:bg-slate-800">
          <ModalCloseButton onClick={close} />
          <PasswordForm {...form} saving={saving} setSaving={setSaving} onClose={onClose} />
        </div>
      </div>
    </Modal>
  );
}

// Mounted anew each time the dialog opens, so it starts out empty.
function PasswordForm({
  tier,
  hasPassword,
  saving,
  setSaving,
  onClose,
}: Omit<AuthPasswordDialogProps, "open"> & {
  saving: boolean;
  setSaving: (saving: boolean) => void;
}) {
  const { t } = useTranslation();
  const [password, setPassword] = useState("");
  const [confirmation, setConfirmation] = useState("");
  const [error, setError] = useState<string | null>(null);

  const save = async () => {
    setError(null);
    setSaving(true);
    const outcome = await request(
      { case: "setAuthPassword", value: { tier, password } },
      { quiet: true },
    );
    setSaving(false);
    if (outcome.ok) onClose();
    else setError(outcome.error);
  };

  const submit = () => {
    if (saving) return;
    if (password === "") setError(t("AuthPasswordDialog.EnterPassword"));
    else if (password !== confirmation) setError(t("AuthPasswordDialog.PasswordsDoNotMatch"));
    else void save();
  };

  return (
    <form
      className="space-y-4"
      onSubmit={event => {
        event.preventDefault();
        submit();
      }}
    >
      <h2 className="pr-8 text-lg leading-tight text-black dark:text-white">
        <Trans
          i18nKey="AuthPasswordDialog.Title"
          values={{ tier: t(`SettingsAccess.Passwords.${tier}.Title`) }}
          components={{ tier: <strong className="font-bold" /> }}
        />
      </h2>
      <InputFieldWithLabel
        label={t("AuthPasswordDialog.NewPassword")}
        type="password"
        autoComplete="new-password"
        value={password}
        autoFocus
        onChange={event => setPassword(event.target.value)}
      />
      <InputFieldWithLabel
        label={t("AuthPasswordDialog.ConfirmPassword")}
        type="password"
        autoComplete="new-password"
        value={confirmation}
        onChange={event => setConfirmation(event.target.value)}
      />
      {error && (
        <p role="alert" className="text-sm text-red-600 dark:text-red-400">
          {error}
        </p>
      )}
      <div className="flex justify-end gap-x-2">
        <Button
          type="submit"
          size="SM"
          theme="primary"
          disabled={saving}
          text={
            saving
              ? t("AuthPasswordDialog.Saving")
              : t(hasPassword ? "SettingsAccess.Passwords.Change" : "SettingsAccess.Passwords.Set")
          }
        />
      </div>
    </form>
  );
}
