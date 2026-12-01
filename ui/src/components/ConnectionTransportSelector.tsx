import { useTranslation } from "react-i18next";

import { Button } from "@/components/Button";
import { OptionCard } from "@/components/OptionCard";
import { TlsMode } from "@/api/gen/system_pb";
import { useSettingsStore } from "@/hooks/stores";
import { useProperty } from "@/hooks/useProperty";
import { openWebsocketOverHttps, websocketSupported } from "@/lib/transport";

/** Browser preference shared by sign-in, settings and connection recovery. */
export default function ConnectionTransportSelector({
  layout = "column",
  variant = "select",
  disabled = false,
  httpsEnabled = true,
}: {
  layout?: "row" | "column";
  variant?: "select" | "switch";
  disabled?: boolean;
  /** From /api/status, for where no session gives the `tlsConfig` property. */
  httpsEnabled?: boolean;
}) {
  const { t } = useTranslation();
  const transport = useSettingsStore(state => state.kvmTransport);
  const setTransport = useSettingsStore(state => state.setKvmTransport);
  const isHttps = window.location.protocol === "https:";
  const supported = websocketSupported();
  const tlsConfig = useProperty("tlsConfig");
  const httpsOff = !httpsEnabled || tlsConfig?.mode === TlsMode.DISABLED;
  const unsupportedReason = supported
    ? null
    : t(
        isHttps
          ? "SettingsAccess.ConnectionTransport.UnsupportedBrowser"
          : "SettingsAccess.ConnectionTransport.RequiresHttps",
      );
  const warning =
    unsupportedReason && isHttps ? (
      <p className="text-sm text-slate-700 dark:text-slate-300">{unsupportedReason}</p>
    ) : null;

  if (variant === "switch") {
    const alternative = transport === "webrtc" ? "websocket" : "webrtc";
    if (alternative === "websocket" && !isHttps) return null;
    return (
      <div className="flex max-w-full flex-col items-center gap-2">
        <Button
          size="SM"
          theme="light"
          disabled={disabled || (alternative === "websocket" && !supported)}
          onClick={() => setTransport(alternative)}
          text={t("SettingsAccess.ConnectionTransport.SwitchTo", {
            transport: alternative === "webrtc" ? "WebRTC" : "WebSocket",
          })}
        />
        {alternative === "websocket" && unsupportedReason && (
          <p className="text-center text-sm text-slate-700 dark:text-slate-300">
            {unsupportedReason}
          </p>
        )}
      </div>
    );
  }

  const options = (
    <div className="grid gap-2 sm:grid-cols-2">
      <OptionCard
        title="WebRTC"
        description={t("SettingsAccess.ConnectionTransport.WebRtcHelp")}
        selected={transport === "webrtc"}
        disabled={disabled}
        onSelect={() => setTransport("webrtc")}
      />
      <OptionCard
        title={
          isHttps ? "WebSocket" : t("SettingsAccess.ConnectionTransport.WebSocketRequiresHttps")
        }
        description={t("SettingsAccess.ConnectionTransport.WebSocketHelp")}
        selected={transport === "websocket"}
        disabled={disabled || (isHttps ? !supported : httpsOff)}
        onSelect={() => (isHttps ? setTransport("websocket") : openWebsocketOverHttps())}
      />
    </div>
  );

  if (layout === "row") {
    return (
      <div className="space-y-4 select-none">
        <div className="space-y-0.5">
          <h3 className="text-base font-semibold text-black dark:text-white">
            {t("SettingsAccess.ConnectionTransport.Title")}
          </h3>
          <p className="text-sm text-slate-700 dark:text-slate-300">
            {t("SettingsAccess.ConnectionTransport.SettingsDescription")}
          </p>
          {warning}
        </div>
        {options}
      </div>
    );
  }

  return (
    <div className="space-y-2">
      <h3 className="text-[0.8125rem] font-semibold text-black dark:text-white">
        {t("SettingsAccess.ConnectionTransport.Title")}
      </h3>
      {options}
      {warning}
    </div>
  );
}
