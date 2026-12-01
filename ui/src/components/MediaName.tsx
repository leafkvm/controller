import { cx } from "@/tv";

/** An image's name line, the same in the Virtual Media popover and the
 * image library: its volume label in bold with the file name after it in
 * small text, or the file name alone in bold when there is no label. */
export function MediaName({
  label,
  name,
  size,
}: {
  label?: string | null;
  name: string;
  /** The bold text's size: "base" in the popover, "sm" in list rows. */
  size: "sm" | "base";
}) {
  const bold = cx("min-w-0 truncate font-semibold text-black dark:text-white", {
    "text-sm": size === "sm",
    "text-base": size === "base",
  });
  return (
    <>
      {label && <span className={cx(bold, "shrink")}>{label}</span>}
      <span
        className={
          label
            ? "min-w-0 shrink-[2] truncate text-xs font-normal text-black dark:text-white"
            : cx(bold, "shrink-[2]")
        }
      >
        {name}
      </span>
    </>
  );
}
