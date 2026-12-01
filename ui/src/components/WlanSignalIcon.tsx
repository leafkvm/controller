import { LuWifi, LuWifiHigh, LuWifiLow, LuWifiZero } from "react-icons/lu";

/** Signal bars for an RSSI in dBm. */
export function WlanSignalIcon({ dbm, className }: { dbm: number; className?: string }) {
  const Icon = dbm > -60 ? LuWifi : dbm > -70 ? LuWifiHigh : dbm > -80 ? LuWifiLow : LuWifiZero;
  return <Icon className={className} />;
}
