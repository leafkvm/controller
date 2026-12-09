import { useMemo } from "react";

import { useSettingsStore } from "@/hooks/stores";
import { keyboards } from "@/keyboardLayouts";

/** The guest OSes a layout id can name (`de-DE-linux`). The same layout
 * types some characters differently per OS; a bare id (`de-DE`) means
 * Windows, as on the device (crates/leafkvm-server/src/input/layouts.rs). */
export const layoutPlatforms = [
  { suffix: "win", label: "Windows" },
  { suffix: "linux", label: "Linux" },
  { suffix: "mac", label: "macOS" },
] as const;

/** A layout id's locale (`de-DE`) and OS suffix (`linux`; `win` if none). */
export function splitLayoutId(id: string): { isoCode: string; platform: string } {
  const dash = id.lastIndexOf("-");
  const suffix = id.slice(dash + 1);
  if (dash > 0 && layoutPlatforms.some(platform => platform.suffix === suffix)) {
    return { isoCode: id.slice(0, dash), platform: suffix };
  }
  return { isoCode: id, platform: layoutPlatforms[0].suffix };
}

/** The id to store for a locale and OS: bare for Windows, which every
 * version reads; suffixed otherwise. */
export function joinLayoutId(isoCode: string, platform: string): string {
  return platform === layoutPlatforms[0].suffix ? isoCode : `${isoCode}-${platform}`;
}

export default function useKeyboardLayout() {
  const { keyboardLayout } = useSettingsStore();

  const keyboardOptions = useMemo(() => {
    return keyboards.map(keyboard => {
      return { label: keyboard.name, value: keyboard.isoCode };
    });
  }, []);

  const platformOptions = useMemo(
    () => layoutPlatforms.map(platform => ({ label: platform.label, value: platform.suffix })),
    [],
  );

  // The device's layout id, split into locale and OS. If we don't have a specific layout,
  // default to "en-US" because that was the original layout developed so it is a good
  // fallback. Additionally, we replace "en_US" with "en-US" because the original
  // server-side code used "en_US" as the default value, but that's not the correct ISO
  // code for English/United State. To ensure we remain backward compatible with devices
  // that have not had their Keyboard Layout selected by the user, we want to treat "en_US"
  // as if it was "en-US" to match the ISO standard codes now used in the keyboardLayouts.
  const { isoCode, platform } = useMemo(() => {
    const id =
      keyboardLayout && keyboardLayout.length > 0
        ? keyboardLayout.replace("en_US", "en-US")
        : "en-US";
    return splitLayoutId(id);
  }, [keyboardLayout]);

  const selectedKeyboard = useMemo(() => {
    // fallback to original behaviour of en-US if no isoCode given or matching layout not found
    return (
      keyboards.find(keyboard => keyboard.isoCode === isoCode) ??
      keyboards.find(keyboard => keyboard.isoCode === "en-US")!
    );
  }, [isoCode]);

  /** The id to type with, the OS spelled out: `de-DE-linux`. */
  const layoutId = `${selectedKeyboard.isoCode}-${platform}`;

  return { keyboardOptions, platformOptions, isoCode, platform, layoutId, selectedKeyboard };
}
