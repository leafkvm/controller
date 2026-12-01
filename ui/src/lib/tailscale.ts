// Mainland China zones, including tzdata's backward-compatible aliases.
const chinaTimezones = new Set([
  "Asia/Shanghai",
  "Asia/Urumqi",
  "Asia/Chongqing",
  "Asia/Chungking",
  "Asia/Harbin",
  "Asia/Kashgar",
  "PRC",
]);

export function showTailscaleAcceleration(
  timezone: string | undefined,
  language: string | undefined,
  wlanCountry: string | undefined,
): boolean {
  // Simplified Chinese is stored/resolved as zh-Hans in this UI.
  const simplifiedChinese = language === "zh-CN" || language === "zh-Hans";
  return (
    wlanCountry === "CN" ||
    (timezone !== undefined && chinaTimezones.has(timezone) && simplifiedChinese)
  );
}
