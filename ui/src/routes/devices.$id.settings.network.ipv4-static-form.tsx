import React, { useState } from "react";
import { useTranslation } from "react-i18next";
import { create } from "@bufbuild/protobuf";
import { LuPlus, LuTrash2 } from "react-icons/lu";

import { Button } from "@components/Button";
import FieldLabel from "@components/FieldLabel";
import InputField, { InputFieldWithLabel } from "@components/InputField";
import {
  DhcpServerConfigSchema,
  Ipv4StaticConfigSchema,
  type Ipv4StaticConfig,
} from "@/api/gen/network_pb";

interface IPv4StaticFormProps {
  onChange: (config: Ipv4StaticConfig) => void;
  /** `network_config.ipv4_static`, absent until a static config exists. */
  staticConfig?: Ipv4StaticConfig;
}

export default function IPv4StaticForm(props: IPv4StaticFormProps) {
  const { onChange } = props;
  // Every edit below spreads this value, so it keeps whatever fields the
  // message grows that this form does not render.
  const staticConfig =
    props.staticConfig ?? create(Ipv4StaticConfigSchema, { address: "", netmask: "", dns: [] });
  const dhcpServerEnabled = Boolean(staticConfig.dhcpServer);

  const [errors, setErrors] = useState<Record<string, string>>({});
  const { t } = useTranslation();

  const handleInputChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const { name, value } = e.target;
    // `gateway` is `optional` on the wire; address/netmask are plain
    // strings, so blanking them means "" rather than absent.
    const newData: Ipv4StaticConfig =
      name === "gateway"
        ? { ...staticConfig, gateway: value === "" ? undefined : value }
        : { ...staticConfig, [name]: value };

    if (errors[name]) {
      setErrors(prev => {
        const newErrors = { ...prev };
        delete newErrors[name];
        return newErrors;
      });
    }
    onChange(newData);
  };

  const handleDHCPServerChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const newDhcpServer = e.target.checked;
    onChange({
      ...staticConfig,
      gateway: newDhcpServer ? undefined : staticConfig.gateway,
      dhcpServer: newDhcpServer
        ? create(DhcpServerConfigSchema, { poolOffset: 50, poolSize: 50 })
        : undefined,
    });
  };

  const handleDnsChange = (index: number, value: string) => {
    const newDns = [...staticConfig.dns];
    newDns[index] = value;

    if (errors[`dns-${index}`]) {
      setErrors(prev => {
        const newErrors = { ...prev };
        delete newErrors[`dns-${index}`];
        return newErrors;
      });
    }
    onChange({ ...staticConfig, dns: newDns });
  };

  const addDnsField = () => {
    onChange({ ...staticConfig, dns: [...staticConfig.dns, ""] });
  };

  const removeDnsField = (index: number) => {
    if (index < 0 || index >= staticConfig.dns.length) {
      return;
    }

    const newDns = staticConfig.dns.slice();
    newDns.splice(index, 1);

    setErrors(prev => {
      const newErrors = { ...prev };
      delete newErrors[`dns-${index}`];
      return newErrors;
    });

    onChange({ ...staticConfig, dns: newDns });
  };

  return (
    <div className="space-y-4 p-4 text-black dark:text-white">
      <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
        <InputFieldWithLabel
          id="ipv4-static-address"
          size="SM"
          name="address"
          label={
            <span className="flex items-center gap-x-1">
              {t("SettingsNetwork.IPv4.Address")} <span className="text-red-500">*</span>
            </span>
          }
          placeholder={t("SettingsNetwork.IPv4.Placeholder.Address")}
          value={staticConfig.address}
          onChange={handleInputChange}
          error={errors.address ?? null}
        />
        <InputFieldWithLabel
          id="ipv4-static-netmask"
          size="SM"
          name="netmask"
          label={
            <span className="flex items-center gap-x-1">
              {t("SettingsNetwork.IPv4.Netmask")} <span className="text-red-500">*</span>
            </span>
          }
          placeholder={t("SettingsNetwork.IPv4.Placeholder.Netmask")}
          value={staticConfig.netmask}
          onChange={handleInputChange}
          error={errors.netmask ?? null}
        />
        <InputFieldWithLabel
          id="ipv4-static-gateway"
          size="SM"
          name="gateway"
          label={t("SettingsNetwork.IPv4.Gateway")}
          placeholder={t("SettingsNetwork.IPv4.Placeholder.Gateway")}
          value={staticConfig.gateway ?? ""}
          onChange={handleInputChange}
          disabled={dhcpServerEnabled}
          error={errors.gateway ?? null}
        />
      </div>

      <div className="space-y-2">
        <div className="flex items-center justify-between">
          <FieldLabel as="span" label={t("SettingsNetwork.IPv4.DnsServers")} />
          <Button
            type="button"
            size="SM"
            theme="light"
            LeadingIcon={LuPlus}
            text={t("SettingsNetwork.IPv4.AddDNS")}
            onClick={addDnsField}
          />
        </div>

        {staticConfig.dns.map((dns, index) => (
          <div key={index} className="flex items-start gap-2">
            <InputField
              size="SM"
              value={dns}
              onChange={e => handleDnsChange(index, e.target.value)}
              placeholder={t("SettingsNetwork.IPv4.Placeholder.DnsServer", { index: index + 1 })}
              aria-label={t("SettingsNetwork.IPv4.Aria.DnsServer", { index: index + 1 })}
              error={errors[`dns-${index}`] ?? null}
            />
            <Button
              type="button"
              size="SM"
              theme="light"
              LeadingIcon={LuTrash2}
              text={t("SettingsNetwork.IPv4.Remove")}
              onClick={() => removeDnsField(index)}
              aria-label={t("SettingsNetwork.IPv4.Aria.RemoveDns", { index: index + 1 })}
            />
          </div>
        ))}
      </div>

      <div className="pt-2">
        <label className="inline-flex items-center gap-2 text-sm font-medium text-black dark:text-slate-200">
          <input
            type="checkbox"
            name="enableDhcpServer"
            checked={dhcpServerEnabled}
            onChange={handleDHCPServerChange}
            className="h-4 w-4 rounded"
          />
          <span>{t("SettingsNetwork.IPv4.EnableDhcpServer")}</span>
        </label>
      </div>
    </div>
  );
}
