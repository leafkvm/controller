import { useRef, useState } from "react";
import clsx from "clsx";
import {
  Combobox as HeadlessCombobox,
  ComboboxInput,
  ComboboxOption,
  ComboboxOptions,
} from "@headlessui/react";

import { tv } from "@/tv";

import Card from "./Card";
import { textboxFrame } from "./InputField";

export interface ComboboxOption {
  value: string;
  label: string;
}

const sizes = {
  XS: "h-[1.53125rem] pl-3 pr-8 text-xs",
  SM: "h-9 pl-3 pr-8 text-[0.8125rem]",
  MD: "h-10 pl-4 pr-10 text-sm",
  LG: "h-12 pl-4 pr-10 px-5 text-base",
} as const;

const comboboxVariants = tv({
  variants: { size: sizes },
});

function getSearchRank(option: ComboboxOption, query: string) {
  const normalizedQuery = query.trim();
  if (!normalizedQuery) return 0;

  const lowerQuery = normalizedQuery.toLowerCase();
  const fields = [option.label, option.value];

  if (fields.some(field => field === normalizedQuery)) return 0;
  if (fields.some(field => field.toLowerCase() === lowerQuery)) return 1;
  if (fields.some(field => field.toLowerCase().startsWith(lowerQuery))) return 2;
  if (fields.some(field => field.toLowerCase().includes(lowerQuery))) return 3;
  return 4;
}

function rankOptions(options: ComboboxOption[], query: string) {
  if (!query.trim()) return options;

  return options
    .map((option, index) => ({
      option,
      index,
      rank: getSearchRank(option, query),
    }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map(({ option }) => option);
}

type BaseProps = React.ComponentProps<typeof HeadlessCombobox>;

interface ComboboxProps extends Omit<BaseProps, "displayValue"> {
  displayValue: (option: ComboboxOption) => string;
  onInputChange: (option: string) => void;
  options: () => ComboboxOption[];
  placeholder?: string;
  emptyMessage?: string;
  size?: keyof typeof sizes;
  disabledMessage?: string;
}

export function Combobox({
  onInputChange,
  displayValue,
  options,
  disabled = false,
  placeholder = "Search...",
  emptyMessage = "No results found",
  size = "MD",
  onChange,
  onClose,
  disabledMessage = "Input disabled",
  ...otherProps
}: ComboboxProps) {
  const inputRef = useRef<HTMLInputElement>(null);
  const [inputValue, setInputValue] = useState("");
  const classes = comboboxVariants({ size });

  return (
    <HeadlessCombobox
      onChange={onChange}
      onClose={() => {
        setInputValue("");
        onClose?.();
      }}
      {...otherProps}
    >
      {() => {
        const displayedOptions = rankOptions(options(), inputValue);

        return (
          <>
            <Card className={clsx("w-auto", textboxFrame)}>
              <ComboboxInput
                ref={inputRef}
                className={clsx(
                  classes,

                  // General styling
                  "block w-full cursor-pointer rounded border-none py-0 font-medium shadow-none outline-0 transition duration-300",

                  // Hover
                  "hover:bg-blue-50/80 active:bg-blue-100/60",

                  // Dark mode
                  "dark:bg-slate-800 dark:text-white dark:hover:bg-slate-700 dark:active:bg-slate-800/60",

                  // Focus is drawn by the frame
                  "focus:ring-0",

                  // Disabled
                  disabled &&
                    "pointer-events-none select-none bg-slate-50 text-slate-500/80 disabled:hover:bg-white dark:bg-slate-800 dark:text-slate-400/80 dark:disabled:hover:bg-slate-800",
                )}
                placeholder={disabled ? disabledMessage : placeholder}
                displayValue={displayValue}
                onChange={event => {
                  const nextValue = event.target.value;
                  setInputValue(nextValue);
                  onInputChange(nextValue);
                }}
                disabled={disabled}
              />
            </Card>

            {displayedOptions.length > 0 && (
              <ComboboxOptions className="hide-scrollbar absolute left-0 z-100 mt-1 max-h-60 w-full overflow-auto rounded-md bg-white py-1 text-sm shadow-lg ring-1 ring-black/5 dark:bg-slate-800 dark:ring-slate-700">
                {displayedOptions.map(option => (
                  <ComboboxOption
                    key={option.value}
                    value={option}
                    className={clsx(
                      // General styling
                      "cursor-default select-none px-4 py-2",

                      // Hover and active states
                      "hover:bg-blue-50/80 ui-active:bg-blue-50/80 ui-active:text-blue-900",

                      // Dark mode
                      "dark:text-slate-300 dark:hover:bg-slate-700 dark:ui-active:bg-slate-700 dark:ui-active:text-blue-200",
                    )}
                  >
                    {option.label}
                  </ComboboxOption>
                ))}
              </ComboboxOptions>
            )}

            {displayedOptions.length === 0 && inputRef.current?.value && (
              <div className="absolute left-0 z-100 mt-1 w-full rounded-md bg-white px-4 py-2 text-sm shadow-lg ring-1 ring-black/5 dark:bg-slate-800 dark:ring-slate-700">
                <div className="text-slate-500 dark:text-slate-400">{emptyMessage}</div>
              </div>
            )}
          </>
        );
      }}
    </HeadlessCombobox>
  );
}
