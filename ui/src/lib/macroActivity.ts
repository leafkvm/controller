import i18n from "i18next";

export function macroActivityLabel(
  activity: {
    kind: "paste" | "keyTapper" | "macro";
    name?: string;
  } | null,
): string {
  if (!activity) return i18n.t("MacroActivity.AnotherUser");
  if (activity.kind === "paste") return i18n.t("Paste text");
  if (activity.kind === "keyTapper") return i18n.t("Key Tapper");
  return activity.name
    ? i18n.t("MacroActivity.NamedMacro", { name: activity.name })
    : i18n.t("MacroActivity.Macro");
}
