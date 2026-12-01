import { useState, useRef, useEffect } from "react";
import { useTranslation } from "react-i18next";
import { LuUser, LuLockKeyhole, LuTrash2, LuX, LuCheck, LuPlus, LuRotateCw } from "react-icons/lu";

import { ErrorCode } from "@/api/gen/common_pb";
import { WlanAuth, type WlanSsid } from "@/api/gen/wlan_pb";
import { request, useSessionGeneration } from "@/hooks/useKvmClient";
import { useKvmEvent, useProperty } from "@/hooks/useProperty";
import notifications from "@/notifications";
import AutoHeight from "@components/AutoHeight";
import LoadingSpinner from "@components/LoadingSpinner";
import { Button } from "@components/Button";
import { GridCard } from "@components/Card";
import DhcpLeaseCard from "@components/DhcpLeaseCard";
import InputField from "@components/InputField";
import { WlanSignalIcon } from "@/components/WlanSignalIcon";
import { wpaStateSimplified } from "@/lib/wlan";

/** Pause between the end of one scan and the next request. */
const SCAN_GAP_MS = 5000;

export default function SettingsWlanStation() {
  const { t } = useTranslation();
  // The connect this page asked for, from the click until it ends: the
  // spinner stays through the gaps between association tries, when
  // `wpa_state` alone looks idle. The server ends every attempt with
  // COMPLETED or a failing `ssid_disabled`.
  const [pending, setPending] = useState<{ ssid: string; generation: number } | null>(null);

  // Everything this page reads is a pushed property: the scan lifecycle
  // (`scanning` + the last completed scan's results) and the supplicant's
  // association state. Nothing is polled.
  const scanState = useProperty("wlanScanState");
  const wpaState = useProperty("wpaState");
  const wlanState = useProperty("wlanState");
  const generation = useSessionGeneration();

  const wlanList = scanState?.ssids ?? [];
  const connectedSsid =
    wpaState && wpaStateSimplified(wpaState.wpaState) === "connected" ? wpaState.ssid : undefined;
  const connectingSsid =
    wpaState && wpaStateSimplified(wpaState.wpaState) === "connecting" ? wpaState.ssid : undefined;
  const pendingSsid = pending?.ssid ?? null;

  // The row of a network being added: its password form stays up through
  // the attempt, and `connectError` takes the form's place if it fails.
  const [connectSsid, setConnectSsid] = useState<string | null>(null);
  const [connectFields, setConnectFields] = useState<{ username: string; psk: string }>({
    username: "",
    psk: "",
  });
  const [connectError, setConnectError] = useState<string | null>(null);

  const closeConnectForm = () => {
    setConnectSsid(null);
    setConnectFields({ username: "", psk: "" });
    setConnectError(null);
  };

  // A failure's reason and retry only last until the user moves on to
  // something else: acting on any other network dismisses them.
  const dismissConnectError = () => {
    if (connectError !== null) closeConnectForm();
  };

  // Cleared rather than masked, so a later link loss brings no spinner
  // back. An attempt's end may also have been missed during a reconnect.
  if (pending && (pending.ssid === connectedSsid || pending.generation !== generation)) {
    setPending(null);
  }
  if (connectSsid !== null && connectSsid === connectedSsid) closeConnectForm();

  useKvmEvent("wpaEvent", wpaEvent => {
    if (wpaEvent.event.case !== "ssidDisabled") return;
    const { ssid, reason } = wpaEvent.event.value;
    if (ssid !== pendingSsid) return;
    setPending(null);
    const message =
      reason === "WRONG_KEY" || reason === "AUTH_FAILED"
        ? t("SettingsWlanStation.WrongCredentials")
        : reason === "TIMEOUT"
          ? t("SettingsWlanStation.ConnectTimedOut")
          : t("SettingsWlanStation.CheckCredentials");
    if (ssid === connectSsid) {
      setConnectError(message);
    } else {
      notifications.failure(t("SettingsWlanStation.ConnectFailed", { ssid }), message);
    }
  });

  const inputRef = useRef<HTMLInputElement>(null);

  // Keep scanning while this page is open — but driven by the scan-state
  // property rather than by a timer: each time the server reports that no
  // scan is running, ask for another one. `scan_wlan`'s ack only means
  // "started"; `wlan_scan_state` is the source of truth for progress.
  // A scan takes the radio off channel, which hurts a working connection:
  // then scan once for a fresh list and leave it to wpa_supplicant's bgscan.
  const scanned = useRef(false);
  const [scanRetry, setScanRetry] = useState(0);
  useEffect(() => {
    if (generation === 0) return;
    if (scanState?.scanning) return;
    if (connectingSsid !== undefined) return;
    if (connectedSsid !== undefined && scanned.current) return;
    const id = window.setTimeout(
      () => {
        scanned.current = true;
        // A busy supplicant (or one that has not come up yet) is expected
        // while another scan or an association is in flight. Nothing may
        // change after it, so try again.
        void request({ case: "scanWlan", value: {} }, { handles: [ErrorCode.BUSY] }).then(
          outcome => {
            if (!outcome.ok && outcome.code === ErrorCode.BUSY) setScanRetry(n => n + 1);
          },
        );
      },
      scanned.current ? SCAN_GAP_MS : 0,
    );
    return () => window.clearTimeout(id);
  }, [scanState, connectingSsid, connectedSsid, generation, scanRetry]);

  const getLockIcon = (auth: WlanAuth) => {
    if (auth === WlanAuth.EAP) {
      return <LuUser className="h-4 w-4" />;
    } else if (auth === WlanAuth.PSK) {
      return <LuLockKeyhole className="h-4 w-4" />;
    }
    return null;
  };

  function bandText(a: boolean, g: boolean) {
    if (a && g) {
      return t("SettingsWlanStation.Band.Both");
    } else if (a) {
      return t("SettingsWlanStation.Band.5Ghz");
    } else if (g) {
      return t("SettingsWlanStation.Band.2_4Ghz");
    }
    return t("SettingsWlanStation.Band.Unknown");
  }

  // `username` / `psk` are `optional` on the wire: omit them rather than
  // sending null. The saved-network list and the association state both
  // come back as property pushes, so there is nothing to re-read here.
  const onClickConnect = async (ssid: string, username?: string, psk?: string) => {
    if (ssid !== connectSsid) dismissConnectError();
    setPending({ ssid, generation });
    const outcome = await request({ case: "connectWlan", value: { ssid, username, psk } });
    if (!outcome.ok) {
      setPending(null);
    }
  };

  // Forgetting a network is what ends an attempt on it. A network being
  // added is not saved yet, so this removes nothing else.
  const onClickAbort = (ssid: string) => {
    setPending(null);
    closeConnectForm();
    void request({ case: "forgetWlan", value: { ssid } });
  };

  const onClickForget = async (ssid: string) => {
    dismissConnectError();
    if (ssid === pendingSsid) setPending(null);
    await request({ case: "forgetWlan", value: { ssid } });
  };

  const onClickDisconnect = async (ssid: string) => {
    dismissConnectError();
    if (ssid === pendingSsid) setPending(null);
    await request({ case: "disconnectWlan", value: { ssid } });
  };

  // Helper to determine which fields are required
  const getRequiredFields = (auth: WlanAuth) => {
    if (auth === WlanAuth.EAP) {
      return { username: true, psk: true };
    }
    if (auth === WlanAuth.PSK) {
      return { username: false, psk: true };
    }

    return { username: false, psk: false };
  };

  const forgetButton = (ssid: string) => {
    return (
      <Button size="SM" theme="light" TrailingIcon={LuTrash2} onClick={() => onClickForget(ssid)} />
    );
  };

  const disconnectButton = (ssid: string) => {
    return (
      <Button size="SM" theme="light" TrailingIcon={LuX} onClick={() => onClickDisconnect(ssid)} />
    );
  };
  // Modified connectButton to handle input expansion
  const connectButton = (ssid: string, saved: boolean, auth: WlanAuth) => {
    if (saved) {
      const loading = connectingSsid === ssid || pendingSsid === ssid;
      // Saved: connect immediately
      return (
        <Button
          size="SM"
          theme="light"
          TrailingIcon={LuCheck}
          loading={loading}
          onClick={() => onClickConnect(ssid)}
        />
      );
    }
    // Not saved: show the form if this is the network being added
    if (connectSsid === ssid) {
      const connecting = pendingSsid === ssid;
      const required = getRequiredFields(auth);
      if (connectError !== null) {
        return (
          <div className="flex min-w-0 items-center gap-x-2">
            <span role="alert" className="text-sm text-red-600 dark:text-red-400">
              {connectError}
            </span>
            <Button
              size="SM"
              theme="light"
              TrailingIcon={LuRotateCw}
              onClick={() => {
                setConnectError(null);
                if (!required.username && !required.psk) void onClickConnect(ssid);
              }}
            />
            <Button size="SM" theme="light" TrailingIcon={LuX} onClick={closeConnectForm} />
          </div>
        );
      }
      return (
        <form
          className="flex items-center gap-x-2"
          onSubmit={e => {
            e.preventDefault();
            void onClickConnect(
              ssid,
              required.username ? connectFields.username : undefined,
              required.psk ? connectFields.psk : undefined,
            );
          }}
        >
          {required.username && (
            <InputField
              ref={inputRef}
              size="SM"
              required
              disabled={connecting}
              placeholder={t("SettingsWlanStation.Placeholder.Username")}
              value={connectFields.username}
              onChange={e => setConnectFields(f => ({ ...f, username: e.target.value }))}
            />
          )}
          {required.psk && (
            <InputField
              ref={!required.username ? inputRef : null}
              size="SM"
              required
              disabled={connecting}
              placeholder={
                auth === WlanAuth.EAP
                  ? t("SettingsWlanStation.Placeholder.Password")
                  : t("SettingsWlanStation.Placeholder.Key")
              }
              value={connectFields.psk}
              onChange={e => setConnectFields(f => ({ ...f, psk: e.target.value }))}
            />
          )}
          <Button
            size="SM"
            theme="light"
            type="submit"
            TrailingIcon={LuCheck}
            loading={connecting}
          />
          <Button
            size="SM"
            theme="light"
            type="button"
            TrailingIcon={LuX}
            onClick={() => (connecting ? onClickAbort(ssid) : closeConnectForm())}
          />
        </form>
      );
    }
    // Default: show connect button
    return (
      <Button
        size="SM"
        theme="light"
        TrailingIcon={LuPlus}
        disabled={pendingSsid !== null}
        onClick={() => {
          const required = getRequiredFields(auth);
          closeConnectForm();
          setConnectSsid(ssid);
          if (!required.username && !required.psk) {
            // Open network, connect immediately
            void onClickConnect(ssid);
          } else {
            setTimeout(() => inputRef.current?.focus(), 0);
          }
        }}
      />
    );
  };

  function isConnectedSsid(ssid: string) {
    return connectedSsid === ssid;
  }
  // Pass status to connectButton in networkList
  const networkList = (status: string, wlanList: WlanSsid[]) => {
    if (wlanList.length === 0) {
      return null; // No networks to display
    }
    const title =
      status === "Connected"
        ? t("SettingsWlanStation.Titles.Connected")
        : status === "Saved"
          ? t("SettingsWlanStation.Titles.Saved")
          : t("SettingsWlanStation.Titles.Available");

    const statusButton = (ssid: string, saved: boolean, auth: WlanAuth) => {
      return isConnectedSsid(ssid) ? (
        <div className="flex gap-x-2">
          {forgetButton(ssid)}
          {disconnectButton(ssid)}
        </div>
      ) : saved ? (
        <div className="flex gap-x-2">
          {forgetButton(ssid)}
          {connectButton(ssid, saved, auth)}
        </div>
      ) : (
        connectButton(ssid, saved, auth)
      );
    };

    return (
      <div className="p-4 text-black dark:text-white">
        <div className="space-y-3">
          <h3 className="text-base font-bold text-slate-900 dark:text-white">{title}</h3>

          <div className="flex gap-x-6 gap-y-2">
            <div className="flex w-full flex-col gap-y-3">
              {wlanList.map(wlan => (
                <div key={wlan.ssid} className="flex items-center justify-between">
                  <div className="flex items-center gap-x-3 truncate">
                    <WlanSignalIcon dbm={wlan.signalLevel} className="h-5 w-5" />
                    <span className="truncate font-medium whitespace-nowrap">{wlan.ssid}</span>
                    {connectSsid != wlan.ssid && (
                      <>
                        {getLockIcon(wlan.auth)}
                        <span className="rounded-sm border border-slate-800/30 px-1 text-xs text-black dark:border-slate-300/20 dark:text-slate-300">
                          {bandText(wlan.aBand, wlan.gBand)}
                        </span>
                      </>
                    )}
                  </div>
                  {statusButton(wlan.ssid, wlan.saved, wlan.auth)}
                </div>
              ))}
              {status === "Connected" && wlanState?.dhcpLease?.ip && (
                <DhcpLeaseCard lease={wlanState.dhcpLease} compact />
              )}
            </div>
          </div>
        </div>
      </div>
    );
  };
  return (
    <div className="space-y-4">
      <div className="space-y-4 pb-2">
        <AutoHeight>
          <GridCard>
            {wlanList.length === 0 && (scanState === undefined || scanState.scanning) && (
              <div
                role="status"
                className="flex items-center gap-x-2 p-4 text-sm text-slate-600 dark:text-slate-300"
              >
                <LoadingSpinner className="h-4 w-4" />
                <span>{t("SettingsWlanStation.Scanning")}</span>
              </div>
            )}
            {networkList(
              "Connected",
              wlanList.filter(wlan => isConnectedSsid(wlan.ssid)),
            )}
            {networkList(
              "Saved",
              wlanList.filter(wlan => wlan.saved && !isConnectedSsid(wlan.ssid)),
            )}
            {networkList(
              "Available",
              wlanList.filter(wlan => wlan.ssid !== connectedSsid && !wlan.saved),
            )}
          </GridCard>
        </AutoHeight>
      </div>
    </div>
  );
}
