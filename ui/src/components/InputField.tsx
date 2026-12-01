import type { Ref } from "react";
import React, { forwardRef, JSX } from "react";
import clsx from "clsx";

import FieldLabel from "@/components/FieldLabel";
import Card from "@/components/Card";
import { tv } from "@/tv";

const sizes = {
  XS: "h-7 px-3 text-xs",
  SM: "h-9 px-3 text-sm",
  MD: "h-10 px-4 text-sm",
  LG: "h-12 py-4 px-5 text-base",
};

/**
 * The frame of a text box, for a Card around the input. The outline stays
 * inside the box, so the box is exactly as tall as a Button of the same size
 * and focus only recolors it, without growing.
 */
export const textboxFrame =
  "-outline-offset-1 focus-within:-outline-offset-2 focus-within:outline-2 focus-within:outline-blue-700 dark:focus-within:outline-blue-500";

const inputVariants = tv({
  variants: { size: sizes },
});

type InputFieldProps = {
  size?: keyof typeof sizes;
  TrailingElm?: React.ReactNode;
  LeadingElm?: React.ReactNode;
  error?: string | null;
} & Omit<JSX.IntrinsicElements["input"], "size">;

type InputFieldWithLabelProps = InputFieldProps & {
  label: React.ReactNode;
  description?: React.ReactNode | string | null;
};

const InputField = forwardRef<HTMLInputElement, InputFieldProps>(function InputField(
  { LeadingElm, TrailingElm, className, size = "MD", error, ...props },
  ref,
) {
  const sizeClasses = inputVariants({ size });
  return (
    <>
      <Card
        className={clsx(
          // General styling
          "relative flex w-full overflow-hidden",

          textboxFrame,

          "[&:has(:user-invalid)]:-outline-offset-2 [&:has(:user-invalid)]:outline-2 [&:has(:user-invalid)]:outline-red-600 dark:[&:has(:user-invalid)]:outline-red-600",

          // Disabled Within
          "disabled-within:pointer-events-none disabled-within:select-none disabled-within:bg-slate-100 dark:disabled-within:bg-slate-700 disabled-within:text-slate-500/80 dark:disabled-within:text-slate-400",
        )}
      >
        {LeadingElm && (
          <div
            className={clsx(
              "pointer-events-none border-r border-r-slate-300 dark:border-r-slate-600",
            )}
          >
            {LeadingElm}
          </div>
        )}
        <input
          ref={ref}
          className={clsx(
            sizeClasses,
            TrailingElm ? "pr-2" : "",
            className,
            "block flex-1 border-0 bg-transparent leading-none placeholder:text-sm placeholder:text-slate-300 dark:placeholder:text-slate-500 focus:ring-0 text-black dark:text-white disabled:text-slate-500 dark:disabled:text-slate-400 dark:disabled:placeholder:text-slate-400",
          )}
          {...props}
        />
        {TrailingElm && (
          <div className="flex items-center pr-3 pointer-events-none">{TrailingElm}</div>
        )}
      </Card>
      {error && <FieldError error={error} />}
    </>
  );
});
InputField.displayName = "InputField";

const InputFieldWithLabel = forwardRef<HTMLInputElement, InputFieldWithLabelProps>(
  function InputFieldWithLabel({ label, description, id, ...props }, ref: Ref<HTMLInputElement>) {
    return (
      <div className="w-full space-y-1">
        {(label || description) && <FieldLabel label={label} id={id} description={description} />}
        <InputField ref={ref as never} id={id} {...props} />
      </div>
    );
  },
);
InputFieldWithLabel.displayName = "InputFieldWithLabel";

export default InputField;
export { InputFieldWithLabel };

export function FieldError({ error }: { error: string | React.ReactNode }) {
  return <div className="mt-1.5 text-[0.8125rem] leading-normal text-red-500">{error}</div>;
}
