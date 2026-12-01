import React, { useState } from "react";
import { Button as HeadlessButton } from "@headlessui/react";
import { Link, useNavigation } from "react-router";
import type { FetcherWithComponents, LinkProps } from "react-router";

import ExtLink from "@/components/ExtLink";
import LoadingSpinner from "@/components/LoadingSpinner";
import { tv, cx } from "@/tv";

const sizes = {
  XS: "h-7 px-2 text-xs",
  // The action bar: XS text, but taller with a bigger glyph, so the bar's
  // icons stay legible without scaling the rest of the page.
  BAR: "h-8 px-2 text-xs",
  SM: "h-9 px-3 text-[0.8125rem]",
  MD: "h-10 px-3.5 text-sm",
  LG: "h-12 px-4 text-base",
  XL: "h-14 px-5 text-base",
};

// Open popover or menu: the same look as an active primary button, so the
// bar shows which panel is out (Headless UI sets data-open on the button).
const OPEN_STATE =
  "group-data-open:bg-blue-700 group-data-open:border-blue-900/60 group-data-open:text-white group-data-open:shadow-sm dark:group-data-open:border-blue-600 group-data-open:group-hover:bg-blue-800";

// Tool button, like a settings sidebar entry: no outline in any state; a
// fill on hover and while pressed; a toggle that is on (aria-pressed) turns
// its glyph blue on a light blue fill, as the active settings entry on
// narrow screens. A button whose popover is open (data-open) keeps the
// pressed fill: a transient menu is not a mode.
const themes = {
  primary: cx(
    // Base styles
    "bg-blue-700 dark:border-blue-600 border border-blue-900/60 text-white shadow-sm",
    // Hover states
    "group-hover:bg-blue-800",
    // Active states
    "group-active:bg-blue-900",
  ),
  danger: cx(
    // Base styles
    "bg-red-600 text-white border-red-700 shadow-xs shadow-red-200/80 dark:border-red-600 dark:shadow-red-900/20",
    // Hover states
    "group-hover:bg-red-700 group-hover:border-red-800 dark:group-hover:bg-red-700 dark:group-hover:border-red-600",
    // Active states
    "group-active:bg-red-800 dark:group-active:bg-red-800",
    // Focus states
    "group-focus:ring-red-700 dark:group-focus:ring-red-600",
  ),
  light: cx(
    // Base styles
    "bg-white text-black border-slate-800/30 shadow-xs dark:bg-slate-800 dark:border-slate-300/20 dark:text-white",
    // Hover states
    "group-hover:bg-blue-50/80 dark:group-hover:bg-slate-700",
    // Active states
    "group-active:bg-blue-100/60 dark:group-active:bg-slate-600",
    // Disabled states
    "group-disabled:group-hover:bg-white dark:group-disabled:group-hover:bg-slate-800",
    OPEN_STATE,
  ),
  lightDanger: cx(
    // Base styles
    "bg-white text-black border-red-400/60 shadow-xs",
    // Hover states
    "group-hover:bg-red-50/80",
    // Active states
    "group-active:bg-red-100/60",
    // Focus states
    "group-focus:ring-red-700",
  ),
  blank: cx(
    // Base styles
    "bg-white/0 text-black border-transparent dark:text-white",
    // Hover states
    "group-hover:bg-white group-hover:border-slate-800/30 group-hover:shadow-sm dark:group-hover:bg-slate-700 dark:group-hover:border-slate-600",
    // Active states
    "group-active:bg-slate-100/80",
    OPEN_STATE,
  ),
  toolbar: cx(
    // Rest: no outline, no fill, a grey glyph
    "bg-transparent text-slate-600 border-transparent dark:text-slate-300",
    // Hover and pressed: a fill, the glyph full strength
    "group-hover:bg-slate-100 group-hover:text-black dark:group-hover:bg-slate-700 dark:group-hover:text-white",
    "group-active:bg-slate-200 dark:group-active:bg-slate-600",
    // Toggled on: blue glyph on a kept fill
    "group-aria-pressed:bg-blue-50 group-aria-pressed:text-blue-700 group-aria-pressed:group-hover:bg-blue-100 dark:group-aria-pressed:bg-blue-900 dark:group-aria-pressed:text-blue-200 dark:group-aria-pressed:group-hover:bg-blue-800",
    // Popover open: the pressed fill, the glyph full strength
    "group-data-open:bg-slate-200 group-data-open:text-black group-data-open:group-hover:bg-slate-200 dark:group-data-open:bg-slate-600 dark:group-data-open:text-white dark:group-data-open:group-hover:bg-slate-600",
    "group-disabled:group-hover:bg-transparent",
  ),
};

const btnVariants = tv({
  base: cx(
    // Base styles
    "border rounded-sm select-none",
    // Size classes
    "justify-center items-center shrink-0",
    // Transition classes
    "outline-hidden transition-all duration-200",
    // Text classes
    "font-display text-center font-medium leading-tight",
    // States
    "group-focus-visible:outline-hidden",
    "group-disabled:opacity-50 group-disabled:pointer-events-none",
  ),

  variants: {
    size: sizes,
    theme: themes,
  },
});

const iconVariants = tv({
  variants: {
    size: {
      // Width too: react-icons SVGs default to width=1em, which would cap
      // the drawn glyph at the text size whatever the height says.
      XS: "h-4 w-4",
      BAR: "h-5 w-5",
      SM: "h-4 w-4",
      MD: "h-6 w-6",
      LG: "h-7 w-7",
      XL: "h-7 w-7",
    },
    theme: {
      primary: "text-white",
      danger: "text-white ",
      light: "text-black dark:text-white group-data-open:text-white",
      lightDanger: "text-black dark:text-white",
      blank: "text-black dark:text-white group-data-open:text-white",
      toolbar:
        "text-slate-600 group-hover:text-black dark:text-slate-300 dark:group-hover:text-white group-aria-pressed:text-blue-700 dark:group-aria-pressed:text-blue-200 group-data-open:text-black dark:group-data-open:text-white",
    },
  },
});

interface ButtonContentPropsType {
  text?: string | React.ReactNode;
  LeadingIcon?: React.FC<{ className: string | undefined }> | null;
  TrailingIcon?: React.FC<{ className: string | undefined }> | null;
  fullWidth?: boolean;
  className?: string;
  textAlign?: "left" | "center" | "right";
  size: keyof typeof sizes;
  theme: keyof typeof themes;
  loading?: boolean;
  /** The keyboard focus ring: from Headless UI's data-focus on <Button>
   * (react-aria: only after keyboard use, not after a click, even when
   * focus is moved by script), from :focus-visible on links and labels. */
  ring?: "data-focus" | "focus-visible";
}

const RINGS = {
  "data-focus":
    "group-data-focus:ring-2 group-data-focus:ring-offset-2 group-data-focus:ring-blue-700",
  "focus-visible":
    "group-focus-visible:ring-2 group-focus-visible:ring-offset-2 group-focus-visible:ring-blue-700",
};

function ButtonContent(props: ButtonContentPropsType) {
  const { text, LeadingIcon, TrailingIcon, fullWidth, className, textAlign, loading } = props;
  const ring = RINGS[props.ring ?? "focus-visible"];

  // Based on the size prop, we'll use the corresponding variant classnames
  const iconClassName = iconVariants(props);
  const btnClassName = btnVariants(props);
  return (
    <div className={cx(className, fullWidth ? "flex" : "inline-flex", btnClassName, ring)}>
      <div
        className={cx(
          "flex w-full min-w-0 items-center gap-x-1.5 text-center",
          textAlign === "left" ? "text-left!" : "",
          textAlign === "center" ? "text-center!" : "",
          textAlign === "right" ? "text-right!" : "",
        )}
      >
        {loading ? (
          <div>
            <LoadingSpinner className={cx(iconClassName, "animate-spin")} />
          </div>
        ) : (
          LeadingIcon && <LeadingIcon className={cx(iconClassName, "shrink-0 justify-start")} />
        )}

        {text && typeof text === "string" ? (
          <span className="relative w-full truncate">{text}</span>
        ) : (
          text
        )}

        {!loading && TrailingIcon && (
          <TrailingIcon className={cx(iconClassName, "shrink-0 justify-end")} />
        )}
      </div>
    </div>
  );
}

// Every other button attribute reaches the <button>: Headless UI's
// PopoverButton/MenuButton (as={Fragment}) rely on data-open, aria-expanded,
// onKeyDown and the like being forwarded.
type ButtonPropsType = Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, "onClick"> &
  React.ComponentProps<typeof ButtonContent> & {
    fetcher?: FetcherWithComponents<unknown>;
    /** A handler that returns a promise keeps the button disabled, with a
     * spinner, until the promise settles: return the request instead of
     * `void`-ing it and the button needs no loading state of its own. */
    onClick?: (event: React.MouseEvent<HTMLButtonElement>) => unknown;
  };

export const Button = React.forwardRef<HTMLButtonElement, ButtonPropsType>(
  (
    {
      type,
      disabled,
      onClick,
      formNoValidate,
      loading,
      fetcher,
      text,
      LeadingIcon,
      TrailingIcon,
      fullWidth,
      className,
      textAlign,
      size,
      theme,
      ...rest
    },
    ref,
  ) => {
    const content = {
      text,
      LeadingIcon,
      TrailingIcon,
      fullWidth,
      className,
      textAlign,
      size,
      theme,
    };
    const navigation = useNavigation();
    const loader = fetcher ? fetcher : navigation;
    const [pending, setPending] = useState(false);
    const busy =
      pending ||
      (loading ??
        (type === "submit" &&
          (loader.state === "submitting" || loader.state === "loading") &&
          loader.formMethod?.toLowerCase() === "post"));
    const classes = cx(
      "group outline-hidden cursor-pointer",
      fullWidth ? "w-full" : "",
      busy ? "pointer-events-none" : "",
    );
    const handleClick = (event: React.MouseEvent<HTMLButtonElement>) => {
      const result = onClick?.(event);
      if (!(result instanceof Promise)) return;
      setPending(true);
      // A rejection still reaches the global unhandledrejection reporter.
      void result.finally(() => setPending(false));
    };
    return (
      <HeadlessButton
        {...rest}
        ref={ref}
        formNoValidate={formNoValidate}
        className={classes}
        // HeadlessButton defaults to "button"; keep the HTML default.
        type={type ?? "submit"}
        disabled={disabled || busy}
        onClick={handleClick}
      >
        <ButtonContent {...content} loading={busy} ring="data-focus" />
      </HeadlessButton>
    );
  },
);

Button.displayName = "Button";

type LinkPropsType = Pick<LinkProps, "to"> &
  React.ComponentProps<typeof ButtonContent> & { disabled?: boolean };
export const LinkButton = ({ to, ...props }: LinkPropsType) => {
  const classes = cx(
    "group outline-hidden",
    props.disabled ? "pointer-events-none opacity-70!" : "",
    props.fullWidth ? "w-full" : "",
    props.loading ? "pointer-events-none" : "",
    props.className,
  );

  if (to.toString().startsWith("http")) {
    return (
      <ExtLink href={to.toString()} className={classes}>
        <ButtonContent {...props} />
      </ExtLink>
    );
  } else {
    return (
      <Link to={to} className={classes}>
        <ButtonContent {...props} />
      </Link>
    );
  }
};

type LabelPropsType = Pick<HTMLLabelElement, "htmlFor"> &
  React.ComponentProps<typeof ButtonContent> & { disabled?: boolean };
export const LabelButton = ({ htmlFor, ...props }: LabelPropsType) => {
  const classes = cx(
    "group outline-hidden block cursor-pointer",
    props.disabled ? "pointer-events-none opacity-70!" : "",
    props.fullWidth ? "w-full" : "",
    props.loading ? "pointer-events-none" : "",
    props.className,
  );

  return (
    <div>
      <label htmlFor={htmlFor} className={classes}>
        <ButtonContent {...props} />
      </label>
    </div>
  );
};
