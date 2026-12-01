import { useCallback } from "react";
import { useNavigate } from "react-router";
import type { NavigateOptions } from "react-router";

/** Preserve relative links and normalize device paths from the root. */
export function getDeviceUiPath(path: string): string {
  if (path.startsWith(".") || path === "") return path;
  return path.startsWith("/") ? path : `/${path}`;
}

export function useDeviceUiNavigation() {
  const navigate = useNavigate();
  const navigateTo = useCallback(
    (path: string, options?: NavigateOptions) => {
      navigate(getDeviceUiPath(path), options);
    },
    [navigate],
  );

  return { navigateTo, getPath: getDeviceUiPath };
}
