import type { TFunction } from "i18next";

// Keep the backend's raw UDC states intact; translate only their display labels.
const USB_STATE_KEYS = new Map<string, string>([
  ["not attached", "NotAttached"],
  ["attached", "Attached"],
  ["powered", "Powered"],
  ["reconnecting", "Reconnecting"],
  ["unauthenticated", "Unauthenticated"],
  ["default", "Default"],
  ["addressed", "Addressed"],
  ["configured", "Configured"],
  ["suspended", "Suspended"],
  ["closed", "Closed"],
]);

export function usbStateText(t: TFunction, state: string | undefined): string | undefined {
  if (state === undefined) return undefined;
  const key = USB_STATE_KEYS.get(state);
  return key ? t(`USBStateStatus.${key}`) : state;
}
