/** wpa_supplicant's raw state string, reduced to what the UI renders. */
export function wpaStateSimplified(wpaState: string): "connecting" | "connected" | "disconnected" {
  switch (wpaState) {
    case "AUTHENTICATING":
    case "ASSOCIATING":
    case "ASSOCIATED":
    case "4WAY_HANDSHAKE":
    case "GROUP_HANDSHAKE":
      return "connecting";
    case "COMPLETED":
      return "connected";
    default:
      return "disconnected";
  }
}
