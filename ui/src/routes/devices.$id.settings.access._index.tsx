import { useCallback, useState } from "react";
import { LuCheck } from "react-icons/lu";
import { useTranslation } from "react-i18next";

import { SettingsPageHeader } from "@components/SettingsPageheader";
import { Button } from "@/components/Button";
import { Checkbox } from "@/components/Checkbox";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { SelectMenuBasic } from "@/components/SelectMenuBasic";
import { SettingsSectionHeader } from "@/components/SettingsSectionHeader";
import ConnectionTransportSelector from "@/components/ConnectionTransportSelector";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import notifications from "@/notifications";
import { TlsMode } from "@/api/gen/system_pb";
import { request } from "@/hooks/useKvmClient";
import { setProperty, useProperty } from "@/hooks/useProperty";
import { TextAreaWithLabel } from "@components/TextArea";
import InputField from "@components/InputField";
import { KvmrcEditor } from "@/components/KvmrcEditor";
import { TIERS } from "@/lib/accessTiers";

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

/** Why an authentication setting cannot be changed now. */
function AuthHint({ children }: { children: React.ReactNode }) {
  return <p className="mt-0.5 text-amber-700 dark:text-amber-400">{children}</p>;
}

export default function SettingsAccessIndexRoute() {
  const { t } = useTranslation();
  const [kvmrcOpen, setKvmrcOpen] = useState(false);

  const { navigateTo } = useDeviceUiNavigation();

  const tlsConfig = useProperty("tlsConfig");
  const additionalWebrtcEndpoint = useProperty("additionalWebrtcEndpoint");
  const authPasswords = useProperty("authPasswordsState");
  const authSettings = useProperty("authSettings");
  const openAccess = authSettings?.openAccess ?? false;
  const approval = !(authSettings?.approvalOff ?? false);
  const passwordTiers = authPasswords?.tiersWithPassword ?? [];
  const [confirmingOpenAccess, setConfirmingOpenAccess] = useState(false);
  const [enablingOpenAccess, setEnablingOpenAccess] = useState(false);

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

  // set_property replaces the message: a patch (openAccess, approvalOff) keeps
  // the rest, the on-screen GUI's first_use_note_shown included.
  const enableOpenAccess = async () => {
    setEnablingOpenAccess(true);
    await setProperty("authSettings", { openAccess: true });
    setEnablingOpenAccess(false);
    setConfirmingOpenAccess(false);
  };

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

          <SettingsSectionHeader
            title={t("SettingsAccess.Authentication.Title")}
            description={t("SettingsAccess.Authentication.Description")}
          />

          <SettingsItem
            title={t("SettingsAccess.OpenAccess.Title")}
            description={
              openAccess ? (
                <strong className="font-bold">
                  {t("SettingsAccess.OpenAccess.DescriptionOn")}
                </strong>
              ) : (
                t("SettingsAccess.OpenAccess.DescriptionOff")
              )
            }
          >
            <Checkbox
              aria-label={t("SettingsAccess.OpenAccess.Title")}
              disabled={authSettings === undefined}
              checked={openAccess}
              onChange={e => {
                // On only once confirmed; off at once.
                if (e.target.checked) setConfirmingOpenAccess(true);
                else void setProperty("authSettings", { openAccess: false });
              }}
            />
          </SettingsItem>
          <ConfirmDialog
            open={confirmingOpenAccess}
            onClose={() => setConfirmingOpenAccess(false)}
            variant="danger"
            title={t("SettingsAccess.OpenAccess.ConfirmTitle")}
            description={t("SettingsAccess.OpenAccess.ConfirmText")}
            confirmText={t("SettingsAccess.OpenAccess.Confirm")}
            isConfirming={enablingOpenAccess}
            onConfirm={() => void enableOpenAccess()}
          />

          <SettingsItem
            title={t("SettingsAccess.Approval.Title")}
            description={
              <>
                {t(
                  !approval
                    ? "SettingsAccess.Approval.PasswordsOnly"
                    : passwordTiers.length > 0
                      ? "SettingsAccess.Approval.Both"
                      : "SettingsAccess.Approval.ApprovalOnly",
                )}
                {openAccess ? (
                  <AuthHint>{t("SettingsAccess.Approval.OpenAccessHint")}</AuthHint>
                ) : (
                  approval &&
                  passwordTiers.length === 0 && (
                    <AuthHint>{t("SettingsAccess.Approval.NoPasswordHint")}</AuthHint>
                  )
                )}
              </>
            }
          >
            <Checkbox
              aria-label={t("SettingsAccess.Approval.Title")}
              // Off needs a password to sign in with.
              disabled={
                authSettings === undefined || openAccess || (approval && passwordTiers.length === 0)
              }
              checked={approval}
              onChange={e => void setProperty("authSettings", { approvalOff: !e.target.checked })}
            />
          </SettingsItem>

          <SettingsItem
            title={t("SettingsAccess.Passwords.Title")}
            description={
              <>
                {t("SettingsAccess.Passwords.Description")}
                {openAccess && <AuthHint>{t("SettingsAccess.Passwords.OpenAccessHint")}</AuthHint>}
              </>
            }
          />

          {TIERS.map(tier => {
            const hasPassword = passwordTiers.includes(tier);
            // Without approval the last password is the only way in.
            const lastPassword = hasPassword && !approval && passwordTiers.length === 1;
            return (
              <SettingsItem
                key={tier}
                title={t(`SettingsAccess.Passwords.${tier}.Title`)}
                description={
                  <>
                    {t(`SettingsAccess.Passwords.${tier}.Description`)}
                    {lastPassword && !openAccess && (
                      <AuthHint>{t("SettingsAccess.Passwords.LastPasswordHint")}</AuthHint>
                    )}
                  </>
                }
              >
                <div className="flex items-center gap-x-2">
                  {hasPassword ? (
                    <>
                      <Button
                        size="SM"
                        theme="light"
                        disabled={openAccess}
                        text={t("SettingsAccess.Passwords.Change")}
                        onClick={() => {
                          navigateTo("./local-auth", {
                            state: { tier, init: "updatePassword" },
                          });
                        }}
                      />
                      <Button
                        size="SM"
                        theme="light"
                        disabled={openAccess || lastPassword}
                        text={t("SettingsAccess.Passwords.Remove")}
                        onClick={() => {
                          navigateTo("./local-auth", {
                            state: { tier, init: "deletePassword" },
                          });
                        }}
                      />
                    </>
                  ) : (
                    <Button
                      size="SM"
                      theme="light"
                      disabled={authPasswords === undefined || openAccess}
                      text={t("SettingsAccess.Passwords.Set")}
                      onClick={() => {
                        navigateTo("./local-auth", {
                          state: { tier, init: "createPassword" },
                        });
                      }}
                    />
                  )}
                </div>
              </SettingsItem>
            );
          })}
        </>
      </div>
    </div>
  );
}
