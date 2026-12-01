/**
 * systemd-networkd reports IPv6 address lifetimes and the DHCPv4 lease
 * timestamp as CLOCK_BOOTTIME microseconds, and `NetworkState` passes them
 * through unchanged (the old JSON-RPC backend pre-formatted them into
 * dates). They only become wall-clock instants once the device's boot
 * moment is known, which is what `system_time.uptime_secs` supplies —
 * hence the one lazy property read on this page.
 */
export function bootUsecToDate(usec: bigint | undefined, uptimeSecs: number | null): Date | null {
  if (usec === undefined || uptimeSecs === null) return null;
  const bootMs = Date.now() - uptimeSecs * 1000;
  return new Date(bootMs + Number(usec) / 1000);
}
