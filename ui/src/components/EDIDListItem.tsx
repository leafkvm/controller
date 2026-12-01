import { LuPencil, LuTrash2 } from "react-icons/lu";

import { ListActionButton } from "@/components/ListActionButton";
import { OptionCard } from "@/components/OptionCard";

interface Props {
  name: string;
  subtitle: string;
  /** The server cannot apply it: marked, and `subtitle` says why. Selecting
   * is disabled; edit and delete still work. */
  invalid?: boolean;
  invalidLabel?: string;
  builtin: boolean;
  active: boolean;
  /** The entry's input is the one in use. The selection of the other input
   * is drawn the same way but grey, so only one entry looks applied. */
  live: boolean;
  builtinLabel: string;
  editLabel: string;
  removeLabel: string;
  onApply: () => void;
  onEdit?: () => void;
  onRemove?: () => void;
}

export function EDIDListItem({
  name,
  subtitle,
  invalid = false,
  invalidLabel,
  builtin,
  active,
  live,
  builtinLabel,
  editLabel,
  removeLabel,
  onApply,
  onEdit,
  onRemove,
}: Props) {
  return (
    <OptionCard
      title={name}
      description={subtitle}
      descriptionTitle={subtitle}
      descriptionError={invalid}
      selected={active}
      muted={!live}
      disabled={invalid}
      onSelect={onApply}
      badges={
        <>
          {builtin && (
            <span className="shrink-0 rounded-sm bg-slate-200 px-1.5 py-0.5 text-[0.625rem] font-medium uppercase tracking-wide text-slate-700 dark:bg-slate-600 dark:text-slate-200">
              {builtinLabel}
            </span>
          )}
          {invalid && (
            <span className="shrink-0 rounded-sm bg-red-100 px-1.5 py-0.5 text-[0.625rem] font-medium uppercase tracking-wide text-red-700 dark:bg-red-900/50 dark:text-red-200">
              {invalidLabel}
            </span>
          )}
        </>
      }
      actions={
        !builtin && (
          <>
            {onEdit && (
              <ListActionButton
                icon={LuPencil}
                label={editLabel}
                onClick={event => {
                  event.stopPropagation();
                  onEdit();
                }}
              />
            )}
            {onRemove && (
              <ListActionButton
                icon={LuTrash2}
                label={removeLabel}
                danger
                onClick={event => {
                  event.stopPropagation();
                  onRemove();
                }}
              />
            )}
          </>
        )
      }
    />
  );
}
