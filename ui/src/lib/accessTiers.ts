// Wire tier names, most privileged first, as the device screen lists them (proto.proto). The name is the
// identity the server understands — it keys the password map, the
// `set_auth_password` request and `auth_passwords_state` — while the
// user-facing labels come from i18n.
export const TIERS = ["full", "control", "read_only"] as const;
export type TierName = (typeof TIERS)[number];
