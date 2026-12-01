export const REMAPPABLE_MODIFIERS = ["control", "alt", "meta"] as const;
export type RemappableModifier = (typeof REMAPPABLE_MODIFIERS)[number];
export type KeyRemap = Record<RemappableModifier, RemappableModifier>;
export type KeyRemapPreset = "pc" | "mac" | "custom";

export const DEFAULT_KEY_REMAP: KeyRemap = {
  control: "control",
  alt: "alt",
  meta: "meta",
};

/** Treat missing or invalid browser preferences as unchanged keys. */
export function normalizeKeyRemap(value: unknown): KeyRemap {
  const result = { ...DEFAULT_KEY_REMAP };
  if (!value || typeof value !== "object") return result;
  for (const source of REMAPPABLE_MODIFIERS) {
    const target = (value as Record<string, unknown>)[source];
    if (REMAPPABLE_MODIFIERS.some(modifier => modifier === target)) {
      result[source] = target as RemappableModifier;
    }
  }
  return result;
}

const leftModifierBits: Record<RemappableModifier, number> = {
  control: 0x01,
  alt: 0x04,
  meta: 0x08,
};

/** Map the native held mask once, preserving sides and combining collisions. */
export function remapModifierMask(modifier: number, preference: unknown): number {
  const mapping = normalizeKeyRemap(preference);
  let result = modifier & 0x22; // Left and right Shift remain unchanged.
  for (const source of REMAPPABLE_MODIFIERS) {
    const from = leftModifierBits[source];
    const to = leftModifierBits[mapping[source]];
    if (modifier & from) result |= to;
    if (modifier & (from << 4)) result |= to << 4;
  }
  return result;
}

export function detectKeyboardPlatform(platform: string, userAgent = "") {
  const identity = `${platform} ${userAgent}`;
  if (/mac|iphone|ipad|ipod/i.test(identity)) return "mac";
  if (/win/i.test(identity)) return "windows";
  if (/linux|cros/i.test(identity)) return "linux";
  return "other";
}

export function keyRemapForPlatform(
  source: ReturnType<typeof detectKeyboardPlatform>,
  target: Exclude<KeyRemapPreset, "custom">,
): KeyRemap {
  if ((source === "mac") === (target === "mac")) return { ...DEFAULT_KEY_REMAP };
  return { control: "control", alt: "meta", meta: "alt" };
}

/** Keep physical positions, displaying the target modifier sent from each slot. */
export function reorderVirtualModifierRows(
  rows: string[],
  platform: ReturnType<typeof detectKeyboardPlatform>,
  preference: unknown,
): string[] {
  const mapping = normalizeKeyRemap(preference);
  const families: Record<string, RemappableModifier> = {
    Control: "control",
    Alt: "alt",
    Meta: "meta",
  };
  const leftOrder: RemappableModifier[] =
    platform === "mac" ? ["control", "alt", "meta"] : ["control", "meta", "alt"];
  const rightOrder = [...leftOrder].reverse();
  const prefixes: Record<RemappableModifier, string> = {
    control: "Control",
    alt: "Alt",
    meta: "Meta",
  };
  // Keep every target available when a custom map cannot form a permutation.
  const canReorder = new Set(Object.values(mapping)).size === REMAPPABLE_MODIFIERS.length;
  return rows.map(row => {
    const keys = row.split(" ");
    for (const side of ["Left", "Right"]) {
      const order = side === "Left" ? leftOrder : rightOrder;
      const slots = keys.flatMap((key, index) => {
        const match = /^(Control|Alt|Meta)(Left|Right)$/.exec(key === "AltGr" ? "AltRight" : key);
        return match?.[2] === side ? [{ index, key, family: families[match[1]] }] : [];
      });
      const sorted = [...slots].sort((a, b) => order.indexOf(a.family) - order.indexOf(b.family));
      slots.forEach((slot, index) => {
        keys[slot.index] = sorted[index].key;
      });
    }
    return keys
      .map(key => {
        if (!canReorder) return key;
        const match = /^(Control|Alt|Meta)(Left|Right)$/.exec(key === "AltGr" ? "AltRight" : key);
        if (!match) return key;
        const source = families[match[1]];
        const target = mapping[source];
        if (source === target) return key;
        if (target === "alt" && match[2] === "Right") return "AltGr";
        return `${prefixes[target]}${match[2]}`;
      })
      .join(" ");
  });
}
