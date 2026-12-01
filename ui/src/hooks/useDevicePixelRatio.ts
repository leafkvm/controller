import { useEffect, useState } from "react";

/** `window.devicePixelRatio`, kept current across browser zoom and moves
 * between screens. */
export function useDevicePixelRatio() {
  const [dpr, setDpr] = useState(() => window.devicePixelRatio || 1);
  useEffect(() => {
    // A resolution query only matches the current ratio, so it fires once
    // on any change; re-arm with the new ratio. Zoom and screen moves also
    // resize the window, which catches browsers that skip the query event.
    const query = window.matchMedia(`(resolution: ${dpr}dppx)`);
    const update = () => setDpr(window.devicePixelRatio || 1);
    query.addEventListener("change", update);
    window.addEventListener("resize", update);
    return () => {
      query.removeEventListener("change", update);
      window.removeEventListener("resize", update);
    };
  }, [dpr]);
  return dpr;
}
