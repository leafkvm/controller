import { type ReactNode, useRef, useState } from "react";
import { LuCheck, LuChevronsUpDown, LuLink, LuSearch } from "react-icons/lu";

import { cn } from "@/lib/utils";
import { Command, CommandGroup, CommandItem, CommandList } from "@/components/ui/command";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";

export interface SearchableOption {
  // Unique among everything shown at once (pinned and listed): cmdk keys
  // its items, and the highlight, by it.
  id: string;
  label: ReactNode;
  aside?: ReactNode; // right-aligned on the first line, e.g. "GMT+8"
  lines?: ReactNode[]; // smaller lines under the label
  selected?: boolean;
  onSelect: () => void;
}

interface SearchableSelectProps {
  // Trigger text; `placeholder` styles it as the "nothing chosen" state.
  // Undefined while the value is not known yet: inert, but not drawn
  // disabled (grey, then fading to white when it arrives).
  label: ReactNode | undefined;
  ariaLabel?: string;
  placeholder?: boolean;
  disabled?: boolean;
  // Always shown on top, even while searching, and kept in view while
  // the list scrolls.
  pinned?: { heading?: string; options: SearchableOption[] };
  heading?: string; // of the searched list, worth setting next to `pinned`
  // The searched list for a query ("" = everything), best match first.
  search: (query: string) => SearchableOption[];
  searchable?: boolean;
  searchPlaceholder?: string;
  searchInputType?: "text" | "url";
  // Prefill the input when opening, e.g. to edit a selected custom URL.
  initialQuery?: string;
  emptyText: string;
  className?: string; // trigger width
  contentClassName?: string; // popover width
  onOpenChange?: (open: boolean) => void;
}

// A select-sized button that opens a searchable list: the settings pages'
// picker for long lists (time zones, WLAN countries).
//
// The search is the caller's (`search`), not cmdk's fuzzy ranking, which
// matches scattered letters; the highlight is controlled, so typing moves
// it to the best match and Enter never lands on a pinned option instead.
export function SearchableSelect({
  label,
  ariaLabel,
  placeholder = false,
  disabled,
  pinned,
  heading,
  search,
  searchable = true,
  searchPlaceholder,
  searchInputType = "text",
  initialQuery = "",
  emptyText,
  className = "w-[8.125rem] sm:w-60",
  contentClassName = "w-70",
  onOpenChange,
}: SearchableSelectProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState("");
  const listRef = useRef<HTMLDivElement>(null);
  const loading = label === undefined;
  const unavailable = disabled || loading;

  const listed = search(query);
  const pinnedOptions = pinned?.options ?? [];
  const selectedId = () => [...pinnedOptions, ...search("")].find(o => o.selected)?.id;

  const groupClass =
    "text-inherit [&_[cmdk-group-heading]]:text-slate-500 dark:[&_[cmdk-group-heading]]:text-slate-400";

  const item = (option: SearchableOption) => (
    <CommandItem
      key={option.id}
      value={option.id}
      className="items-start data-[selected=true]:bg-blue-50/80 data-[selected=true]:text-black dark:data-[selected=true]:bg-slate-700 dark:data-[selected=true]:text-white"
      onSelect={() => {
        if (unavailable) return;
        setOpen(false);
        onOpenChange?.(false);
        if (!option.selected) option.onSelect();
      }}
    >
      <LuCheck
        className={cn("mt-0.5 h-4 w-4 shrink-0", option.selected ? "opacity-100" : "opacity-0")}
      />
      <div className="min-w-0 flex-1">
        <div className="flex">
          <span className="truncate">{option.label}</span>
          {option.aside && (
            <span className="ml-auto shrink-0 pl-2 text-xs text-slate-500 dark:text-slate-400">
              {option.aside}
            </span>
          )}
        </div>
        {option.lines?.map((line, i) => (
          <div key={i} className="text-xs text-slate-500 dark:text-slate-400">
            {line}
          </div>
        ))}
      </div>
    </CommandItem>
  );

  return (
    <Popover
      open={open && !unavailable}
      onOpenChange={next => {
        if (next && unavailable) return;
        setOpen(next);
        onOpenChange?.(next);
        setQuery(initialQuery);
        // Opens on the current value rather than the top of the list.
        setActive(
          initialQuery.trim()
            ? (search(initialQuery)[0]?.id ?? "")
            : (selectedId() ?? pinnedOptions[0]?.id ?? ""),
        );
      }}
    >
      <PopoverTrigger asChild>
        <button
          role="combobox"
          aria-label={ariaLabel}
          aria-expanded={open && !unavailable}
          aria-busy={loading}
          disabled={unavailable}
          // Same box as SelectMenuBasic size SM, so a row lines up with the
          // other settings controls.
          className={cn(
            "flex h-9 items-center justify-between rounded-sm border border-slate-800/30 bg-white px-3 text-[0.8125rem] font-medium text-black shadow-xs transition duration-300 hover:bg-blue-50/80 active:bg-blue-100/60 disabled:pointer-events-none dark:border-slate-300/30 dark:bg-slate-800 dark:text-white dark:hover:bg-slate-700",
            disabled &&
              "disabled:bg-slate-50 disabled:text-slate-500/80 dark:disabled:bg-slate-800 dark:disabled:text-slate-400/80",
            className,
          )}
        >
          <span
            title={typeof label === "string" ? label : undefined}
            className={cn("truncate", placeholder && "text-slate-500 dark:text-slate-400")}
          >
            {label}
          </span>
          <LuChevronsUpDown className="ml-2 h-4 w-4 shrink-0 opacity-50" />
        </button>
      </PopoverTrigger>
      <PopoverContent
        // The app's slate palette, as SelectMenuBasic, rather than the
        // neutral shadcn tokens the popover and list default to.
        className={cn(
          "max-w-[calc(100vw-2rem)] border-slate-800/30 bg-white p-0 text-black dark:border-slate-300/30 dark:bg-slate-800 dark:text-white",
          contentClassName,
        )}
        align="end"
        // Radix closes on Escape at the document; the key must not go on
        // to the settings modal, which would close as well.
        onKeyDown={e => e.key === "Escape" && e.stopPropagation()}
      >
        <Command
          value={active}
          onValueChange={setActive}
          shouldFilter={false}
          tabIndex={searchable ? undefined : 0}
          aria-label={ariaLabel}
          className="bg-transparent text-inherit"
        >
          {/* Not CommandInput: cmdk re-highlights its first item on every
              search change, which may be a pinned option. */}
          {searchable && (
            <div className="flex items-center border-b border-slate-800/10 px-3 dark:border-slate-300/20">
              {searchInputType === "url" ? (
                <LuLink className="mr-2 h-4 w-4 shrink-0 opacity-50" />
              ) : (
                <LuSearch className="mr-2 h-4 w-4 shrink-0 opacity-50" />
              )}
              <input
                aria-label={searchPlaceholder}
                type={searchInputType}
                autoCapitalize={searchInputType === "url" ? "none" : undefined}
                spellCheck={searchInputType === "url" ? false : undefined}
                autoFocus
                value={query}
                onChange={e => {
                  const q = e.target.value;
                  setQuery(q);
                  // The best match is highlighted, so show it.
                  listRef.current?.scrollTo({ top: 0 });
                  setActive(
                    q.trim()
                      ? (search(q)[0]?.id ?? "")
                      : (selectedId() ?? pinnedOptions[0]?.id ?? ""),
                  );
                }}
                placeholder={searchPlaceholder}
                className="flex h-9 w-full border-0 bg-transparent py-3 text-sm shadow-none outline-none placeholder:text-slate-500 dark:placeholder:text-slate-400 focus:ring-0"
              />
            </div>
          )}
          <CommandList ref={listRef}>
            {pinnedOptions.length > 0 && (
              <CommandGroup
                heading={pinned?.heading}
                className={cn(
                  groupClass,
                  "sticky top-0 z-10 border-b border-slate-800/10 bg-white dark:border-slate-300/20 dark:bg-slate-800",
                )}
              >
                {pinnedOptions.map(item)}
              </CommandGroup>
            )}
            {listed.length > 0 ? (
              <CommandGroup heading={heading} className={groupClass}>
                {listed.map(item)}
              </CommandGroup>
            ) : (
              <div className="py-6 text-center text-sm">{emptyText}</div>
            )}
          </CommandList>
        </Command>
      </PopoverContent>
    </Popover>
  );
}
