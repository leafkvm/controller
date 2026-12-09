import { Popover, PopoverButton, PopoverPanel, useClose } from "@headlessui/react";
import { ReactNode, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { LuSettings } from "react-icons/lu";
import { RiGamepadLine, RiKeyboardBoxLine, RiMouseLine, RiUDiskLine } from "react-icons/ri";

import { getWebHid, useWebHidStore } from "@/api/hid";
import { Button } from "@components/Button";
import { GridCard } from "@components/Card";
import { PopoverHeader } from "@components/popovers/PopoverHeader";
import { Ipv4Mode } from "@/api/gen/network_pb";
import { WlanMode } from "@/api/gen/wlan_pb";
import { cx } from "@/tv";
import { useDeviceUiNavigation } from "@/hooks/useAppNavigation";
import {
  reportFailure,
  useKvmAccess,
  useConnectionState,
  useKvmConnection,
} from "@/hooks/useKvmClient";
import { useHidStore, useUiStore } from "@/hooks/stores";
import { useCanReadProperty, useProperty } from "@/hooks/useProperty";
import { driveStatus } from "@/hooks/useVirtualMedia";
import { WlanSignalIcon } from "@/components/WlanSignalIcon";
import { wpaStateSimplified } from "@/lib/wlan";

export type LinkState = "up" | "busy" | "off";

// A working link is plain text, one still coming up amber, an unused one
// dimmed like an unlit lock key. (Not green when up: a row of green labels
// is noise, and green against red is lost on colour-blind users.)
const STATE_TEXT: Record<LinkState, string> = {
  up: "",
  busy: "text-amber-600 dark:text-amber-400",
  off: "text-slate-800/30 dark:text-slate-300/30",
};

/** The enabled USB functions, as the device's own screen shows them: only
 * once the target has configured the gadget, the disk lit with an image in. */
function UsbRoles() {
  const { t } = useTranslation();
  const config = useProperty("usbConfig");
  const hasGamepad = useWebHidStore(state => state.sessions.length > 0);
  const inserted = driveStatus(useProperty("virtualMediaState")) === "inserted";
  const iconClass = "size-6 text-slate-900 dark:text-white";
  return (
    <span className="flex items-center gap-x-1">
      {config?.keyboard && (
        <span title={t("Keyboard")}>
          <RiKeyboardBoxLine className={iconClass} />
        </span>
      )}
      {hasGamepad ? (
        <span title={t("GamepadPopover.Title")}>
          <RiGamepadLine className={iconClass} />
        </span>
      ) : (
        (config?.absoluteMouse || config?.relativeMouse) && (
          <span title={t("Mouse")}>
            <RiMouseLine className={iconClass} />
          </span>
        )
      )}
      {config?.massStorage && (
        <span title={t("Virtual Media")}>
          <RiUDiskLine
            className={cx(iconClass, !inserted && "text-slate-400! dark:text-slate-500!")}
          />
        </span>
      )}
    </span>
  );
}

export function StatusPanel({
  title,
  value,
  extra,
  rows,
  settingsPath,
}: {
  title: string;
  value?: string;
  extra?: ReactNode;
  rows?: { name: string; value: ReactNode }[];
  settingsPath: string;
}) {
  const { t } = useTranslation();
  const close = useClose();
  const { navigateTo } = useDeviceUiNavigation();
  const { setDisableVideoFocusTrap } = useUiStore();
  // Settings is for admins only, so nobody else gets the link into it.
  const { canAdmin } = useKvmAccess();

  return (
    <GridCard>
      <div className="space-y-3 p-4 py-3">
        <PopoverHeader
          title={title}
          closable={false}
          actions={
            canAdmin && (
              <div title={t("StatusPopover.OpenSettings")}>
                <Button
                  size="XS"
                  theme="blank"
                  aria-label={t("StatusPopover.OpenSettings")}
                  LeadingIcon={LuSettings}
                  onClick={() => {
                    setDisableVideoFocusTrap(true);
                    close();
                    navigateTo(settingsPath);
                  }}
                />
              </div>
            )
          }
        />
        <div className="space-y-1 text-xs text-slate-700 tabular-nums dark:text-slate-200">
          {(value || extra) && (
            <div className="flex min-h-6 items-center justify-between gap-x-3">
              <span className="min-w-0 break-words">{value}</span>
              {extra}
            </div>
          )}
          {rows?.map(row => (
            <div key={row.name} className="flex min-h-6 items-center justify-between gap-x-3">
              <span className="shrink-0 font-semibold">{row.name}</span>
              <span className="min-w-0 break-words text-right">{row.value}</span>
            </div>
          ))}
        </div>
      </div>
    </GridCard>
  );
}

/** One link in the info bar: its name, the state in the tooltip, and its
 * details with a way to Settings on click. */
export function StatusItem({
  name,
  label,
  title,
  state,
  onOpenChange,
  panel,
}: {
  name: string;
  label: string;
  /** The tooltip: name and current status. */
  title: string;
  state: LinkState;
  onOpenChange: (name: string, open: boolean) => void;
  panel: ReactNode;
}) {
  const { setDisableVideoFocusTrap } = useUiStore();
  return (
    <Popover title={title}>
      <PopoverButton
        aria-label={title}
        className={cx(
          "cursor-pointer whitespace-nowrap rounded-sm hover:underline focus:outline-hidden focus-visible:ring-2 focus-visible:ring-blue-700",
          STATE_TEXT[state],
        )}
        onClick={() => setDisableVideoFocusTrap(true)}
      >
        {label}
      </PopoverButton>
      <PopoverPanel
        anchor={{ to: "top start", gap: "0.25rem" }}
        transition
        className={cx(
          "z-10 flex w-80 origin-bottom flex-col overflow-visible!",
          "transition duration-300 ease-out data-closed:translate-y-2 data-closed:opacity-0",
        )}
      >
        {({ open }) => {
          onOpenChange(name, open);
          return <div className="w-full">{panel}</div>;
        }}
      </PopoverPanel>
    </Popover>
  );
}

/** 255.255.255.0 to 24; undefined for anything that is not a contiguous mask. */
function prefixLength(netmask: string): number | undefined {
  const octets = netmask.split(".").map(Number);
  if (octets.length !== 4 || octets.some(o => !Number.isInteger(o) || o < 0 || o > 255)) {
    return undefined;
  }
  const bits = octets.map(o => o.toString(2).padStart(8, "0")).join("");
  return /^1*0*$/.test(bits) ? bits.indexOf("0") + (bits.includes("0") ? 0 : 32) : undefined;
}

/** Same reading of networkd's operational state as the device's own screen. */
/** The address with its prefix length when the netmask is known. */
function addressWithPrefix(
  ipv4: string | undefined,
  ipv6: string | undefined,
  netmask: string | undefined,
): string | undefined {
  const address = ipv4 ?? ipv6;
  const prefix = ipv4 && netmask ? prefixLength(netmask) : undefined;
  return address && prefix !== undefined ? `${address}/${prefix}` : address;
}

function useEthernetStatus(): {
  value?: string;
  cidr?: string;
  gateway?: string;
  state: LinkState;
} {
  const { t } = useTranslation();
  const net = useProperty("ethernetState");
  const config = useProperty("networkConfig");
  switch (net?.operationalState) {
    case undefined:
      return { state: "off" };
    case "routable": {
      const lease = net.dhcpLease?.ip ? net.dhcpLease : undefined;
      const fixed = config?.ipv4Mode === Ipv4Mode.STATIC ? config.ipv4Static : undefined;
      const address = net.ipv4 ?? net.ipv6;
      return {
        value: address ?? t("StatusPopover.Connected"),
        cidr: addressWithPrefix(net.ipv4, net.ipv6, lease?.netmask ?? fixed?.netmask),
        gateway: lease?.routers[0] ?? fixed?.gateway,
        state: "up",
      };
    }
    case "carrier":
    case "degraded":
      return { value: t("StatusPopover.Configuring"), state: "busy" };
    default:
      return { value: t("StatusPopover.NotConnected"), state: "off" };
  }
}

function useWlanStatus(): {
  /** The status line, when there is no connection to detail. */
  value?: string;
  /** For the tooltip. */
  summary?: string;
  ssid?: string;
  dbm?: number;
  cidr?: string;
  gateway?: string;
  state: LinkState;
} {
  const { t } = useTranslation();
  const config = useProperty("wlanConfig");
  const net = useProperty("wlanState");
  const wpa = useProperty("wpaState");
  if (!config) return { state: "off" };
  if (config.mode === WlanMode.DISABLED) {
    return { value: t("StatusPopover.Disabled"), state: "off" };
  }
  if (config.mode === WlanMode.AP) {
    return {
      value: `${t("StatusPopover.Hotspot")}: ${config.ap?.ssid ?? ""}`,
      state: "up",
    };
  }
  switch (wpa ? wpaStateSimplified(wpa.wpaState) : "disconnected") {
    case "connected": {
      const routable = net?.operationalState === "routable";
      const lease = routable && net.dhcpLease?.ip ? net.dhcpLease : undefined;
      return {
        value: routable ? undefined : t("StatusPopover.Configuring"),
        summary: routable
          ? [wpa?.ssid, net.ipv4 ?? net.ipv6].filter(Boolean).join(", ")
          : t("StatusPopover.Configuring"),
        ssid: wpa?.ssid,
        dbm: wpa?.signalStrengthDbm,
        cidr: routable ? addressWithPrefix(net.ipv4, net.ipv6, lease?.netmask) : undefined,
        gateway: lease?.routers[0],
        state: routable ? "up" : "busy",
      };
    }
    case "connecting":
      return { value: t("StatusPopover.Connecting"), state: "busy" };
    default:
      return { value: t("StatusPopover.NotConnected"), state: "off" };
  }
}

function useUsbStatus(): { value: string; state: LinkState; configured: boolean } {
  const { t } = useTranslation();
  const usbState = useHidStore(state => state.usbState);
  // The backend also emits raw UDC states, which read as disconnected.
  switch (usbState as string) {
    case "configured":
      return { value: t("USBStateStatus.Connected"), state: "up", configured: true };
    case "attached":
    case "addressed":
      return { value: t("USBStateStatus.Connecting"), state: "busy", configured: false };
    case "suspended":
      return { value: t("USBStateStatus.LowPowerMode"), state: "busy", configured: false };
    default:
      return { value: t("USBStateStatus.Disconnected"), state: "off", configured: false };
  }
}

/** LAN, WLAN, USB and Gamepad at a glance, as segments of the info bar. */
export default function ConnectionStatus({
  onOpenChange,
}: {
  onOpenChange: (name: string, open: boolean) => void;
}) {
  const { t } = useTranslation();
  // These properties keep their last value when the session drops: do not
  // present a lost device's links as up.
  const live = useConnectionState() === "connected";
  const client = useKvmConnection(state => state.client);
  const { canControl } = useKvmAccess();
  const usbConfig = useProperty("usbConfig");
  const gamepadEnabled = usbConfig?.gamepad ?? true;
  const { sessions, inReports, addSession, removeDevice } = useWebHidStore();
  const [connectingGamepad, setConnectingGamepad] = useState(false);
  const hid = getWebHid();
  const lan = useEthernetStatus();
  const wlan = useWlanStatus();
  const usb = useUsbStatus();
  // A lower tier does not receive these links' state: leave them out rather
  // than show them as down.
  const showLan = useCanReadProperty("ethernetState");
  const showWlan = useCanReadProperty("wlanState");
  const showUsb = useCanReadProperty("usbState");

  useEffect(() => {
    if (!client || !gamepadEnabled) {
      for (const s of useWebHidStore.getState().sessions) s.close();
    }
  }, [client, gamepadEnabled]);

  const handleConnectGamepad = async () => {
    if (!hid || !client || !gamepadEnabled) return;
    setConnectingGamepad(true);
    try {
      const devices = await hid.requestDevice({
        filters: [
          { usagePage: 0x01, usage: 0x05 },
          { usagePage: 0x01, usage: 0x04 },
        ],
      });
      const gamepads = devices.filter(d =>
        d.collections.some(c => c.usagePage === 0x01 && (c.usage === 0x05 || c.usage === 0x04)),
      );
      const targets = gamepads.length > 0 ? [gamepads[0]] : devices.slice(0, 1);
      for (const device of targets) {
        if (sessions.some(s => s.device === device)) continue;
        if (!device.opened) await device.open();
        const session = await client.openHid(device, () => {
          useWebHidStore.setState(state => ({
            sessions: state.sessions.filter(s => s.device !== device),
          }));
        });
        addSession(session);
      }
    } catch (error) {
      reportFailure(error);
    } finally {
      setConnectingGamepad(false);
    }
  };

  const tooltip = (name: string, value?: string) => (value ? `${name}: ${value}` : name);
  const lanName = t("StatusPopover.Ethernet");
  const wlanName = t("WLAN");
  const usbName = t("USBStateStatus.USB");
  const gamepadName = t("GamepadPopover.Title");
  const activeGamepad = sessions[0]?.device;
  const gamepadHex = activeGamepad
    ? `${activeGamepad.vendorId.toString(16).padStart(4, "0")}:${activeGamepad.productId.toString(16).padStart(4, "0")}`
    : undefined;
  const gamepadValue = !gamepadEnabled
    ? t("StatusPopover.Disabled")
    : !hid
      ? t("GamepadPopover.Unsupported")
      : activeGamepad
        ? undefined
        : t("StatusPopover.NotConnected");

  return (
    <>
      {showLan && (
        <StatusItem
          name="status-lan"
          title={tooltip(lanName, lan.cidr ?? lan.value)}
          state={live ? lan.state : "off"}
          label={lanName}
          onOpenChange={onOpenChange}
          panel={
            <StatusPanel
              title={lanName}
              value={lan.cidr ? undefined : lan.value}
              rows={[
                ...(lan.cidr ? [{ name: t("StatusPopover.Address"), value: lan.cidr }] : []),
                ...(lan.gateway ? [{ name: t("StatusPopover.Gateway"), value: lan.gateway }] : []),
              ]}
              settingsPath="/settings/network"
            />
          }
        />
      )}
      {showWlan && (
        <StatusItem
          name="status-wlan"
          title={tooltip(wlanName, wlan.summary ?? wlan.value)}
          state={live ? wlan.state : "off"}
          label={wlanName}
          onOpenChange={onOpenChange}
          panel={
            <StatusPanel
              title={wlanName}
              value={wlan.value}
              rows={[
                ...(wlan.ssid ? [{ name: t("StatusPopover.Ssid"), value: wlan.ssid }] : []),
                ...(wlan.dbm !== undefined
                  ? [
                      {
                        name: t("StatusPopover.Rssi"),
                        value: (
                          <span className="inline-flex items-center gap-x-1">
                            {wlan.dbm} dBm
                            <WlanSignalIcon dbm={wlan.dbm} className="size-5" />
                          </span>
                        ),
                      },
                    ]
                  : []),
                ...(wlan.cidr ? [{ name: t("StatusPopover.Address"), value: wlan.cidr }] : []),
                ...(wlan.gateway
                  ? [{ name: t("StatusPopover.Gateway"), value: wlan.gateway }]
                  : []),
              ]}
              settingsPath="/settings/wlan"
            />
          }
        />
      )}
      {showUsb && (
        <StatusItem
          name="status-usb"
          title={tooltip(usbName, usb.value)}
          state={live ? usb.state : "off"}
          label={usbName}
          onOpenChange={onOpenChange}
          panel={
            <StatusPanel
              title={usbName}
              value={usb.value}
              extra={live && usb.configured && <UsbRoles />}
              settingsPath="/settings/hardware#usb"
            />
          }
        />
      )}
      <StatusItem
        name="status-gamepad"
        title={tooltip(
          gamepadName,
          activeGamepad
            ? activeGamepad.productName || t("GamepadPopover.UnknownDevice")
            : gamepadValue,
        )}
        state={live && gamepadEnabled && activeGamepad ? "up" : "off"}
        label={gamepadName}
        onOpenChange={onOpenChange}
        panel={
          <StatusPanel
            title={gamepadName}
            value={gamepadValue}
            extra={
              live &&
              canControl &&
              gamepadEnabled &&
              hid &&
              !activeGamepad && (
                <Button
                  size="XS"
                  theme="primary"
                  loading={connectingGamepad}
                  text={t("GamepadPopover.Connect")}
                  onClick={() => void handleConnectGamepad()}
                />
              )
            }
            rows={
              activeGamepad
                ? [
                    {
                      name: t("GamepadPopover.Device"),
                      value: activeGamepad.productName || t("GamepadPopover.UnknownDevice"),
                    },
                    ...(gamepadHex
                      ? [{ name: t("GamepadPopover.VidPid"), value: gamepadHex }]
                      : []),
                    { name: "Reports", value: String(inReports) },
                    ...(canControl
                      ? [
                          {
                            name: "",
                            value: (
                              <Button
                                size="XS"
                                theme="light"
                                text={t("GamepadPopover.Disconnect")}
                                onClick={() => removeDevice(activeGamepad)}
                              />
                            ),
                          },
                        ]
                      : []),
                  ]
                : undefined
            }
            settingsPath="/settings/hardware#usb"
          />
        }
      />
    </>
  );
}
