import { cn, tv } from "tailwind-variants";

export { tv };
export const cx = (...inputs: Parameters<typeof cn>): string => cn(...inputs) ?? "";
