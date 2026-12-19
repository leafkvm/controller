import { useCallback, useState } from "react";
import type { IconType } from "react-icons";
import { IoMdUnlock } from "react-icons/io";
import { IoKey } from "react-icons/io5";
import { LuCheck, LuPencil, LuTrash2 } from "react-icons/lu";
import { MdAdminPanelSettings, MdMouse, MdTouchApp, MdVisibility } from "react-icons/md";
import { useTranslation } from "react-i18next";

import { SettingsPageHeader } from "@components/SettingsPageheader";
import { AuthPasswordDialog } from "@/components/AuthPasswordDialog";
import { Button } from "@/components/Button";
import { Checkbox } from "@/components/Checkbox";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { SelectMenuBasic } from "@/components/SelectMenuBasic";
import SettingsNestedSection from "@/components/SettingsNestedSection";
import { SettingsSectionHeader } from "@/components/SettingsSectionHeader";
import ConnectionTransportSelector from "@/components/ConnectionTransportSelector";
import notifications from "@/notifications";
import { TlsMode } from "@/api/gen/system_pb";
import { request } from "@/hooks/useKvmClient";
import { setProperty, useProperty } from "@/hooks/useProperty";
import { TextAreaWithLabel } from "@components/TextArea";
import InputField from "@components/InputField";
import { KvmrcEditor } from "@/components/KvmrcEditor";
import { useKvmClientContext } from "@/providers/KvmClientContext";
import { TIERS, type TierName } from "@/lib/accessTiers";
import { cx } from "@/tv";

import { SettingsItem } from "./devices.$id.settings";

// `TLSState` (mode + certificate + privateKey) is gone. `Property.tls_config`
// carries the MODE ONLY: the custom pair is stored as files and written
// through `Request.set_tls_certificate`, and is deliberately not readable
// back (system.proto). So this page no longer prefills the textareas — it
// says a certificate is stored and offers to replace it.

const IPV4_SEGMENT = "(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)";
const IPV4_REGEX = new RegExp(`^(${IPV4_SEGMENT}\\.){3}${IPV4_SEGMENT}$`);
const DOMAIN_REGEX =
  /^(?=.{1,253}$)(?!-)[A-Za-z0-9-]{1,63}(?<!-)(\.(?!-)[A-Za-z0-9-]{1,63}(?<!-))*$/;

const isValidIpv6Address = (address: string) => {
  try {
    new URL(`http://[${address}]/`);
    return true;
  } catch {
    return false;
  }
};

function validateAdditionalEndpoint(rawValue: string) {
  const value = rawValue.trim();
  if (!value) return null;

  let host = "";
  let portPart = "";

  if (value.startsWith("[")) {
    const closingIndex = value.indexOf("]");
    if (closingIndex === -1) return "IPv6 addresses must use [address]:port format";
    host = value.slice(1, closingIndex);
    if (value[closingIndex + 1] !== ":") {
      return "IPv6 addresses must include a port";
    }
    portPart = value.slice(closingIndex + 2);
  } else {
    const lastColon = value.lastIndexOf(":");
    if (lastColon === -1) return "Endpoint must include a port (example: host:3478)";
    host = value.slice(0, lastColon);
    portPart = value.slice(lastColon + 1);
  }

  if (!host) return "Host is required";
  if (!portPart) return "Port is required";
  if (!/^\d+$/.test(portPart)) return "Port must be a number between 1 and 65535";

  const portNumber = Number(portPart);
  if (portNumber < 1 || portNumber > 65535) {
    return "Port must be a number between 1 and 65535";
  }

  if (host.includes(":")) {
    if (!isValidIpv6Address(host)) return "Invalid IPv6 address";
  } else if (IPV4_REGEX.test(host)) {
    // valid IPv4
  } else if (DOMAIN_REGEX.test(host)) {
    // valid domain
  } else {
    return "Host must be a valid IP address or domain name";
  }

  return null;
}

const TIER_ICONS: Record<TierName, IconType> = {
  full: MdAdminPanelSettings,
  control: MdMouse,
  read_only: MdVisibility,
};

const RedTrash = ({ className }: { className?: string }) => (
  <LuTrash2 className={cx(className, "text-red-600 dark:text-red-400")} />
);

/** Filled green: the tier has a password; empty grey: it has none. */
function PasswordStatus({ isSet }: { isSet: boolean }) {
  const { t } = useTranslation();
  const label = t(isSet ? "SettingsAccess.Passwords.IsSet" : "SettingsAccess.Passwords.NotSet");
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      className={cx(
        "ml-2 size-2.5 shrink-0 rounded-full border-2",
        isSet
          ? "border-green-600 bg-green-600 dark:border-green-500 dark:bg-green-500"
          : "border-slate-400 dark:border-slate-500",
      )}
    />
  );
}

function AuthWarning({ children }: { children: React.ReactNode }) {
  return (
    <p role="status" className="text-sm font-medium text-yellow-700 dark:text-yellow-300">
      {children}
    </p>
  );
}

/**
 * How web sign-in works, laid out like the Authentication pages on the
 * device screen: under Open Access, approval and the passwords do not apply
 * and are hidden.
 */
function AuthenticationSection() {
  const { t } = useTranslation();
  const authSettings = useProperty("authSettings");
  const authPasswords = useProperty("authPasswordsState");
  const loginState = useProperty("authLoginState");
  const openAccess = authSettings?.openAccess ?? false;
  const approval = !(authSettings?.approvalOff ?? false);
  const passwordTiers = authPasswords?.tiersWithPassword ?? [];

  const [editing, setEditing] = useState<{ tier: TierName; hasPassword: boolean } | null>(null);
  const [editorOpen, setEditorOpen] = useState(false);

  const [removing, setRemoving] = useState<TierName | null>(null);
  const [removeOpen, setRemoveOpen] = useState(false);
  const [removePending, setRemovePending] = useState(false);
  const removePassword = async (tier: TierName) => {
    setRemovePending(true);
    // No password: remove the tier's.
    await request({ case: "setAuthPassword", value: { tier } });
    setRemovePending(false);
    setRemoveOpen(false);
  };

  // Turning Open Access off signs out whoever came in through it: ask first
  // if this browser did, or may have (a sign-in from before it was recorded).
  const { loginMethod } = useKvmClientContext();
  const [confirming, setConfirming] = useState(false);

  // set_property replaces the message: a patch (openAccess, approvalOff)
  // keeps the rest.
  const turnOpenAccessOff = () => {
    if (loginMethod === "approval" || loginMethod === "password")
      void setProperty("authSettings", { openAccess: false });
    else setConfirming(true);
  };

  return (
    <>
      <SettingsSectionHeader
        title={t("SettingsAccess.Authentication.Title")}
        description={t("SettingsAccess.Authentication.Description")}
      />

      <SettingsItem
        leadingIcon={IoMdUnlock}
        title={t("SettingsAccess.OpenAccess.Title")}
        description={t("SettingsAccess.OpenAccess.Description")}
      >
        <Checkbox
          aria-label={t("SettingsAccess.OpenAccess.Title")}
          disabled={authSettings === undefined}
          checked={openAccess}
          onChange={e => {
            if (e.target.checked) void setProperty("authSettings", { openAccess: true });
            else turnOpenAccessOff();
          }}
        />
      </SettingsItem>
      <ConfirmDialog
        open={confirming}
        onClose={() => setConfirming(false)}
        variant="warning"
        title={t("SettingsAccess.OpenAccess.OffTitle")}
        description={
          <div className="space-y-2">
            <p>
              {t(
                loginMethod === "open_access"
                  ? "SettingsAccess.OpenAccess.OffText"
                  : "SettingsAccess.OpenAccess.OffMaybe",
              )}
            </p>
            {!approval && passwordTiers.length === 0 && (
              <AuthWarning>{t("SettingsAccess.OpenAccess.OffNoMethod")}</AuthWarning>
            )}
          </div>
        }
        confirmText={t("SettingsAccess.OpenAccess.OffConfirm")}
        onConfirm={() => {
          setConfirming(false);
          void setProperty("authSettings", { openAccess: false });
        }}
      />

      {openAccess ? (
        <AuthWarning>{t("SettingsAccess.OpenAccess.Warning")}</AuthWarning>
      ) : (
        <>
          <SettingsItem
            leadingIcon={MdTouchApp}
            title={t("SettingsAccess.Approval.Title")}
            description={t("SettingsAccess.Approval.Description")}
          >
            <Checkbox
              aria-label={t("SettingsAccess.Approval.Title")}
              disabled={authSettings === undefined}
              checked={approval}
              onChange={e => void setProperty("authSettings", { approvalOff: !e.target.checked })}
            />
          </SettingsItem>

          <SettingsItem
            leadingIcon={IoKey}
            title={t("SettingsAccess.Passwords.Title")}
            description={t("SettingsAccess.Passwords.Description")}
          />
          <SettingsNestedSection>
            <div className="space-y-4">
              {TIERS.map(tier => {
                const hasPassword = passwordTiers.includes(tier);
                return (
                  <SettingsItem
                    key={tier}
                    leadingIcon={TIER_ICONS[tier]}
                    title={t(`SettingsAccess.Passwords.${tier}.Title`)}
                    status={authPasswords && <PasswordStatus isSet={hasPassword} />}
                    description={t(`SettingsAccess.Passwords.${tier}.Description`)}
                  >
                    <div className="flex items-center gap-x-2">
                      {hasPassword && (
                        <Button
                          size="SM"
                          theme="light"
                          LeadingIcon={RedTrash}
                          aria-label={t("SettingsAccess.Passwords.Remove")}
                          onClick={() => {
                            setRemoving(tier);
                            setRemoveOpen(true);
                          }}
                        />
                      )}
                      <Button
                        size="SM"
                        theme="light"
                        LeadingIcon={LuPencil}
                        aria-label={t(
                          hasPassword
                            ? "SettingsAccess.Passwords.Change"
                            : "SettingsAccess.Passwords.Set",
                        )}
                        disabled={authPasswords === undefined}
                        onClick={() => {
                          setEditing({ tier, hasPassword });
                          setEditorOpen(true);
                        }}
                      />
                    </div>
                  </SettingsItem>
                );
              })}
            </div>
          </SettingsNestedSection>
          {loginState?.noMethodEnabled && (
            <AuthWarning>{t("SettingsAccess.Authentication.NoMethod")}</AuthWarning>
          )}
        </>
      )}
      {editing && (
        <AuthPasswordDialog {...editing} open={editorOpen} onClose={() => setEditorOpen(false)} />
      )}
      {removing && (
        <ConfirmDialog
          open={removeOpen}
          onClose={() => setRemoveOpen(false)}
          variant="danger"
          title={t("SettingsAccess.Passwords.RemoveTitle", {
            tier: t(`SettingsAccess.Passwords.${removing}.Title`),
          })}
          description={t("SettingsAccess.Passwords.RemoveText")}
          confirmText={t("SettingsAccess.Passwords.Remove")}
          isConfirming={removePending}
          onConfirm={() => void removePassword(removing)}
        />
      )}
    </>
  );
}

export default function SettingsAccessIndexRoute() {
  const { t } = useTranslation();
  const [kvmrcOpen, setKvmrcOpen] = useState(false);

  const tlsConfig = useProperty("tlsConfig");
  const additionalWebrtcEndpoint = useProperty("additionalWebrtcEndpoint");

  // "Custom" is a UI mode the user can be in before anything is written,
  // so the select's value is the pushed mode unless the user has opened
  // the custom form.
  const [customSelected, setCustomSelected] = useState(false);
  const [tlsCert, setTlsCert] = useState<string>("");
  const [tlsKey, setTlsKey] = useState<string>("");

  const tlsMode = customSelected ? TlsMode.CUSTOM : tlsConfig?.mode;
  const hasStoredCertificate = tlsConfig?.mode === TlsMode.CUSTOM;

  // `edit ?? property`: no seeding effect, no clobbering of in-flight
  // typing when the property is re-pushed.
  const [endpointEdit, setEndpointEdit] = useState<string | undefined>(undefined);
  const savedAdditionalEndpoint = additionalWebrtcEndpoint?.endpoint ?? "";
  const additionalEndpoint = endpointEdit ?? savedAdditionalEndpoint;

  const applyTlsMode = useCallback(
    async (mode: TlsMode) => {
      const outcome = await setProperty("tlsConfig", { mode });
      if (!outcome.ok) return false;
      notifications.success(t("SettingsAccess.TlsUpdated"));
      return true;
    },
    [t],
  );

  const handleTlsModeChange = (value: string) => {
    const mode = Number(value) as TlsMode;
    setCustomSelected(mode === TlsMode.CUSTOM);
    // Disabled / self-signed apply straight away; custom waits for a pair.
    if (mode !== TlsMode.CUSTOM) void applyTlsMode(mode);
  };

  // Order matters: set_tls_certificate only validates and stores the
  // files, and setting mode = CUSTOM with no stored pair is an Error.
  const handleCustomTlsUpdate = useCallback(async () => {
    const stored = await request({
      case: "setTlsCertificate",
      value: { certificate: tlsCert, privateKey: tlsKey },
    });
    if (!stored.ok) return;
    if (await applyTlsMode(TlsMode.CUSTOM)) {
      setTlsCert("");
      setTlsKey("");
      setCustomSelected(false);
    }
  }, [tlsCert, tlsKey, applyTlsMode]);

  const handleAdditionalEndpointSave = useCallback(async () => {
    const currentError = validateAdditionalEndpoint(additionalEndpoint);
    if (currentError) {
      notifications.error(currentError);
      return;
    }

    // `endpoint` is optional: absent = none configured, never "".
    const outcome = await setProperty("additionalWebrtcEndpoint", {
      endpoint: additionalEndpoint.trim() === "" ? undefined : additionalEndpoint.trim(),
    });
    if (!outcome.ok) return;
    setEndpointEdit(undefined);
    notifications.success(t("SettingsAccess.UdpEndpointUpdated"));
  }, [additionalEndpoint, t]);

  return (
    <div className="space-y-4">
      <SettingsPageHeader
        title={t("SettingsAccess.Title")}
        description={t("SettingsAccess.Description")}
      />

      <div className="space-y-4">
        <SettingsSectionHeader
          title={t("SettingsAccess.Local.Title")}
          description={t("SettingsAccess.Local.Description")}
        />
        <>
          <SettingsItem
            title={t("SettingsAccess.HttpsMode.Title")}
            description={t("SettingsAccess.HttpsMode.Description")}
          >
            <SelectMenuBasic
              size="SM"
              value={tlsMode?.toString()}
              onChange={e => handleTlsModeChange(e.target.value)}
              options={[
                {
                  value: String(TlsMode.DISABLED),
                  label: t("SettingsAccess.HttpsMode.Disabled"),
                },
                {
                  value: String(TlsMode.SELF_SIGNED),
                  label: t("SettingsAccess.HttpsMode.SelfSigned"),
                },
                { value: String(TlsMode.CUSTOM), label: t("SettingsAccess.HttpsMode.Custom") },
              ]}
            />
          </SettingsItem>

          <ConnectionTransportSelector layout="row" />

          <SettingsItem
            title={t("SettingsAccess.TerminalStartup.Title")}
            description={t("SettingsAccess.TerminalStartup.Description")}
          >
            <Button
              size="SM"
              theme="light"
              text={t("SettingsAccess.TerminalStartup.Edit")}
              onClick={() => setKvmrcOpen(true)}
            />
          </SettingsItem>
          {kvmrcOpen && <KvmrcEditor onClose={() => setKvmrcOpen(false)} />}

          {tlsMode === TlsMode.CUSTOM && (
            <div className="mt-4 space-y-4">
              <div className="space-y-4">
                <SettingsItem
                  title={t("SettingsAccess.TlsCertificate.Title")}
                  description={t("SettingsAccess.TlsCertificate.Description")}
                />
                {hasStoredCertificate && (
                  <p className="text-sm text-slate-600 dark:text-slate-400">
                    {t("SettingsAccess.TlsCertificate.StoredNotice")}
                  </p>
                )}
                <div className="space-y-4">
                  <TextAreaWithLabel
                    label={t("SettingsAccess.TlsCertificate.CertificateLabel")}
                    rows={3}
                    placeholder={"-----BEGIN CERTIFICATE-----\n...\n-----END CERTIFICATE-----"}
                    value={tlsCert}
                    onChange={e => setTlsCert(e.target.value)}
                  />
                </div>

                <div className="space-y-4">
                  <div className="space-y-4">
                    <TextAreaWithLabel
                      label={t("SettingsAccess.TlsCertificate.PrivateKeyLabel")}
                      description={t("SettingsAccess.TlsCertificate.PrivateKeyDescription")}
                      rows={3}
                      placeholder={"-----BEGIN PRIVATE KEY-----\n...\n-----END PRIVATE KEY-----"}
                      value={tlsKey}
                      onChange={e => setTlsKey(e.target.value)}
                    />
                  </div>
                </div>
              </div>
              <div className="flex items-center gap-x-2">
                <Button
                  size="SM"
                  theme="primary"
                  text={t("SettingsAccess.TlsCertificate.UpdateButton")}
                  disabled={tlsCert.trim() === "" || tlsKey.trim() === ""}
                  onClick={() => handleCustomTlsUpdate()}
                />
              </div>
            </div>
          )}

          <SettingsItem
            title={t("SettingsAccess.AdditionalUdpEndpoint.Title")}
            description={t("SettingsAccess.AdditionalUdpEndpoint.Description")}
          >
            <div className="flex items-center gap-x-2">
              {additionalEndpoint !== savedAdditionalEndpoint && (
                <Button
                  size="SM"
                  theme="primary"
                  TrailingIcon={LuCheck}
                  onClick={() => handleAdditionalEndpointSave()}
                />
              )}
              <InputField
                size="SM"
                value={additionalEndpoint}
                disabled={additionalWebrtcEndpoint === undefined}
                onChange={e => setEndpointEdit(e.target.value)}
                placeholder="hostname:port"
              />
            </div>
          </SettingsItem>

          <AuthenticationSection />
        </>
      </div>
    </div>
  );
}
