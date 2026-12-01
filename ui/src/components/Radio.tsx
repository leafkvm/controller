import { forwardRef, JSX } from "react";
import clsx from "clsx";

import { tv, cx } from "@/tv";

const sizes = {
  SM: "w-4 h-4",
  MD: "w-5 h-5",
};

const radioVariants = tv({
  base: cx(
    "block shrink-0 rounded-full",

    "transition-colors",

    // Disabled
    "disabled:pointer-events-none disabled:opacity-30",
  ),
  variants: { size: sizes },
});

type RadioProps = {
  size?: keyof typeof sizes;
} & Omit<JSX.IntrinsicElements["input"], "size" | "type">;

const Radio = forwardRef<HTMLInputElement, RadioProps>(function Radio(
  { size = "MD", className, ...props },
  ref,
) {
  return (
    <input ref={ref} {...props} type="radio" className={clsx(radioVariants({ size }), className)} />
  );
});
Radio.displayName = "Radio";

export default Radio;
