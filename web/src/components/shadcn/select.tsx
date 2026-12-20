import type { ComponentProps, JSXElementConstructor, ReactNode } from "react";
import * as SelectPrimitive from "@ui-sdk/react/select";
import { cn } from "@/lib/cn";
import { CheckmarkIcon, ChevronUpDownIcon } from "../icons/sf";
import { fieldChrome } from "../shared/dialogChrome";
import { menuItemClass, popupPanelClass } from "../ui/Menu";

// shadcn's select on the UI SDK's, in ServeMate's look: a field-like trigger
// as wide as every row's control, and the app's popup box and menu rows
// (`Menu.tsx`). The SDK gives the behaviour: arrow keys, typing to find,
// Escape, and focus back on the trigger.
//
//   <Select value={value} onValueChange={…}>
//     <SelectTrigger aria-label="Effort">{label}</SelectTrigger>
//     <SelectContent>
//       <SelectItem value="low" label="Low">Low</SelectItem>
//     </SelectContent>
//   </Select>

/** A part's props, with its class name as a plain string. */
type Styled<Part extends JSXElementConstructor<any>> = Omit<
  ComponentProps<Part>,
  "className"
> & {
  className?: string;
};

const Select = SelectPrimitive.Select;

/** A dropdown's trigger: a field-like box with the choice and a chevron.
    The popover of a dropdown-like control uses it too. */
const selectTriggerClass = `${fieldChrome} relative flex h-[34px] w-[172px] shrink-0 cursor-pointer items-center gap-2 overflow-hidden ps-3 pe-2.5 text-start text-caption font-medium text-text-primary transition-colors hover:bg-surface-hover`;

/** The trigger, the width of every row's control (`CONTROL_WIDTH`). What it
    shows is cut short with an ellipsis. */
function SelectTrigger({
  className,
  children,
  ...props
}: Styled<typeof SelectPrimitive.SelectTrigger> & { children?: ReactNode }) {
  return (
    <SelectPrimitive.SelectTrigger
      className={cn(selectTriggerClass, className)}
      {...props}
    >
      <span className="min-w-0 flex-1 truncate">{children}</span>
      <ChevronUpDownIcon size={12} className="text-text-muted" />
    </SelectPrimitive.SelectTrigger>
  );
}

/** The popup: under the trigger, its left edge on the trigger's, at least
    as wide, and moved back into the window when it would leave it. */
function SelectContent({
  className,
  side = "bottom",
  align = "start",
  sideOffset = 4,
  collisionPadding = 8,
  ...props
}: Styled<typeof SelectPrimitive.SelectContent>) {
  return (
    <SelectPrimitive.SelectContent
      side={side}
      align={align}
      sideOffset={sideOffset}
      collisionPadding={collisionPadding}
      className={cn(
        popupPanelClass,
        "max-h-[min(320px,var(--available-height))] min-w-(--anchor-width) text-text-primary",
        className,
      )}
      {...props}
    />
  );
}

const SelectGroup = SelectPrimitive.SelectGroup;

/** A group's small heading. */
function SelectLabel({
  className,
  ...props
}: Styled<typeof SelectPrimitive.SelectGroupLabel>) {
  return (
    <SelectPrimitive.SelectGroupLabel
      className={cn("px-2.5 pt-2 pb-1 text-eyebrow text-text-muted", className)}
      {...props}
    />
  );
}

/** A choice: its words, then a tick on the chosen one, or `end` instead. */
function SelectItem({
  className,
  children,
  end,
  ...props
}: Styled<typeof SelectPrimitive.SelectItem> & {
  children?: ReactNode;
  /** What the row ends with in place of the tick. */
  end?: ReactNode;
}) {
  return (
    <SelectPrimitive.SelectItem
      className={cn(menuItemClass, "min-h-8 py-1", className)}
      {...props}
    >
      <span className="min-w-0 flex-1 truncate">{children}</span>
      {end ?? (
        <SelectPrimitive.SelectItemIndicator>
          <CheckmarkIcon />
        </SelectPrimitive.SelectItemIndicator>
      )}
    </SelectPrimitive.SelectItem>
  );
}

function SelectSeparator({
  className,
  ...props
}: Styled<typeof SelectPrimitive.SelectSeparator>) {
  return (
    <SelectPrimitive.SelectSeparator
      className={cn("mx-1 my-1 h-px bg-border", className)}
      {...props}
    />
  );
}

export {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectSeparator,
  SelectTrigger,
  selectTriggerClass,
};
