import { useCallback, useMemo, useState } from "react";
import { useClose } from "@headlessui/react";
import { useTranslation } from "react-i18next";
import { create } from "@bufbuild/protobuf";

import { GridCard } from "@components/Card";
import { PopoverHeader } from "@components/popovers/PopoverHeader";
import { ErrorCode } from "@/api/gen/common_pb";
import { WakeOnLanDeviceSchema } from "@/api/gen/network_pb";
import { useUiStore } from "@/hooks/stores";
import { request, useIsConnected, useKvmAccess } from "@/hooks/useKvmClient";
import { setProperty, useProperty } from "@/hooks/useProperty";
import notifications from "@/notifications";

import EmptyStateCard from "./EmptyStateCard";
import DeviceList from "./DeviceList";
import AddDeviceForm from "./AddDeviceForm";

export default function WakeOnLanModal() {
  const { t } = useTranslation();
  const { canAdmin } = useKvmAccess();
  // The saved list is a settable property: it is pushed on connect and
  // re-pushed after every write, so there is nothing to sync by hand.
  const wakeOnLanDevices = useProperty("wakeOnLanDevices");
  const storedDevices = useMemo(() => wakeOnLanDevices?.devices ?? [], [wakeOnLanDevices]);
  const [showAddForm, setShowAddForm] = useState(false);
  const { setDisableVideoFocusTrap } = useUiStore();
  const isConnected = useIsConnected();
  const close = useClose();
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [addDeviceErrorMessage, setAddDeviceErrorMessage] = useState<string | null>(null);

  const onSendMagicPacket = useCallback(
    async (macAddress: string) => {
      setErrorMessage(null);
      if (!isConnected) return;

      const outcome = await request(
        { case: "sendWolPacket", value: { macAddress } },
        { handles: [ErrorCode.INVALID_ARGUMENT] },
      );
      if (!outcome.ok) {
        if (outcome.code === ErrorCode.INVALID_ARGUMENT) {
          setErrorMessage(t("WakeOnLan.Errors.InvalidMacAddress"));
        }
        return;
      }
      notifications.success(t("WakeOnLan.Notifications.MagicPacketSent"));
      setDisableVideoFocusTrap(false);
      close();
    },
    [close, isConnected, setDisableVideoFocusTrap, t],
  );

  const onDeleteDevice = useCallback(
    async (index: number) => {
      if (!canAdmin) return;
      // `wake_on_lan_devices` holds the whole list, so a delete is a
      // rewrite of the list — but still through setProperty's merge, since
      // the message may grow other fields.
      const devices = storedDevices.filter((_, i) => i !== index);
      await setProperty("wakeOnLanDevices", { devices });
    },
    [canAdmin, storedDevices],
  );

  const onAddDevice = useCallback(
    async (name: string, macAddress: string) => {
      if (!canAdmin || !name || !macAddress) return;
      const devices = [...storedDevices, create(WakeOnLanDeviceSchema, { name, macAddress })];
      const outcome = await setProperty("wakeOnLanDevices", { devices });
      if (outcome.ok) setShowAddForm(false);
    },
    [canAdmin, storedDevices],
  );

  return (
    <GridCard>
      <div className="space-y-4 p-4 py-3">
        <div className="grid h-full grid-rows-(--grid-headerBody)">
          <div className="space-y-4">
            <PopoverHeader
              title={t("WakeOnLan.Title")}
              description={t("WakeOnLan.Description")}
              onClose={() => setDisableVideoFocusTrap(false)}
            />

            {showAddForm && canAdmin ? (
              <AddDeviceForm
                setShowAddForm={setShowAddForm}
                errorMessage={addDeviceErrorMessage}
                setErrorMessage={setAddDeviceErrorMessage}
                onAddDevice={onAddDevice}
              />
            ) : storedDevices.length === 0 ? (
              <EmptyStateCard setShowAddForm={setShowAddForm} />
            ) : (
              <DeviceList
                storedDevices={storedDevices}
                errorMessage={errorMessage}
                onSendMagicPacket={onSendMagicPacket}
                onDeleteDevice={onDeleteDevice}
                setShowAddForm={setShowAddForm}
              />
            )}
          </div>
        </div>
      </div>
    </GridCard>
  );
}
