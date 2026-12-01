import { useEffect } from "react";
import { useLocation } from "react-router";

/** Scrolls to the element named by the URL hash (`#usb`, `#macros`):
 * the router does not do this itself. */
export function useScrollToHash() {
  const { hash } = useLocation();
  useEffect(() => {
    if (hash) document.getElementById(hash.slice(1))?.scrollIntoView();
  }, [hash]);
}
