import { useSettingsStore } from "@/hooks/stores";

const TRANSPORT_PARAM = "transport";

/** WebCodecs exist only in a secure context, so this is false over HTTP. */
export function websocketSupported(): boolean {
  return (
    window.location.protocol === "https:" &&
    window.isSecureContext &&
    typeof VideoDecoder !== "undefined" &&
    typeof AudioDecoder !== "undefined"
  );
}

/** Reopens this page over HTTPS asking for WebSocket. Settings live in
 * localStorage, which is per origin, so the choice travels in the URL. */
export function openWebsocketOverHttps() {
  const url = new URL(window.location.href);
  url.protocol = "https:";
  url.port = "";
  url.searchParams.set(TRANSPORT_PARAM, "websocket");
  window.location.assign(url);
}

/** The receiving end, run once before the first render. */
export function applyTransportFromUrl() {
  const url = new URL(window.location.href);
  if (url.searchParams.get(TRANSPORT_PARAM) !== "websocket") return;
  if (websocketSupported()) useSettingsStore.getState().setKvmTransport("websocket");
  url.searchParams.delete(TRANSPORT_PARAM);
  window.history.replaceState(window.history.state, "", url);
}
