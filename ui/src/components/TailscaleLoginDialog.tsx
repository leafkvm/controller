// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

import { useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/Button";
import { InputFieldWithLabel } from "@/components/InputField";
import Modal, { ModalCloseButton } from "@/components/Modal";
import { OptionCard } from "@/components/OptionCard";
import { normalizeLoginServer, tailscaleLoginArgs } from "@/lib/tailscale";

interface TailscaleLoginDialogProps {
  open: boolean;
  /** The login server in the prefs when it is not the official one, else "". */
  currentServer: string;
  /** Accept Routes and Accept DNS, carried over to a fresh profile. */
  prefs?: { acceptRoutes: boolean; acceptDns: boolean };
  onClose: () => void;
  /** Runs `tailscale <args>`; its output shows the login link. */
  onLogin: (args: string[]) => void;
}

/**
 * Logging in to Tailscale: its own coordination server, or an alternative
 * one such as Headscale, whose address is typed here.
 */
export function TailscaleLoginDialog({ open, onClose, ...form }: TailscaleLoginDialogProps) {
  return (
    <Modal open={open} onClose={onClose}>
      <div className="mx-auto max-w-md px-4">
        <div className="pointer-events-auto relative w-full rounded-lg bg-white p-6 text-left shadow-xl dark:bg-slate-800">
          <ModalCloseButton onClick={onClose} />
          <LoginForm {...form} onClose={onClose} />
        </div>
      </div>
    </Modal>
  );
}

// Mounted anew each time the dialog opens, starting from the server in use.
function LoginForm({
  currentServer,
  prefs,
  onClose,
  onLogin,
}: Omit<TailscaleLoginDialogProps, "open">) {
  const { t } = useTranslation();
  const [alternative, setAlternative] = useState(currentServer !== "");
  const [address, setAddress] = useState(currentServer);
  const [error, setError] = useState<string | null>(null);

  const submit = () => {
    let target = "";
    if (alternative) {
      const server = normalizeLoginServer(address);
      if ("error" in server) {
        setError(
          server.error === "empty"
            ? t("SettingsVpn.LoginServer.EnterAddress")
            : t("SettingsVpn.LoginServer.InvalidAddress"),
        );
        return;
      }
      target = server.url;
    }
    onLogin(tailscaleLoginArgs(target, currentServer, prefs));
    onClose();
  };

  return (
    <form
      className="space-y-4"
      onSubmit={event => {
        event.preventDefault();
        submit();
      }}
    >
      <h2 className="pr-8 text-lg font-bold leading-tight text-black dark:text-white">
        {t("SettingsVpn.LoginServer.DialogTitle")}
      </h2>
      <div className="space-y-2">
        <OptionCard
          title={t("SettingsVpn.LoginServer.Official")}
          description={t("SettingsVpn.LoginServer.OfficialDescription")}
          selected={!alternative}
          onSelect={() => {
            setAlternative(false);
            setError(null);
          }}
        />
        <OptionCard
          title={t("SettingsVpn.LoginServer.Alternative")}
          description={t("SettingsVpn.LoginServer.AlternativeDescription")}
          selected={alternative}
          onSelect={() => setAlternative(true)}
        />
      </div>
      {alternative && (
        <InputFieldWithLabel
          id="tailscale-login-server"
          label={t("SettingsVpn.LoginServer.Address")}
          type="text"
          inputMode="url"
          autoComplete="url"
          spellCheck={false}
          placeholder="https://headscale.example.com"
          value={address}
          autoFocus
          error={error}
          onChange={event => {
            setAddress(event.target.value);
            setError(null);
          }}
        />
      )}
      <p className="text-sm text-slate-600 dark:text-slate-400">
        {t("SettingsVpn.LoginServer.Hint")}
      </p>
      <div className="flex justify-end gap-x-2">
        <Button size="SM" theme="light" text={t("SettingsVpn.Cancel")} onClick={onClose} />
        <Button type="submit" size="SM" theme="primary" text={t("SettingsVpn.Login")} />
      </div>
    </form>
  );
}
