import type { ComponentProps } from "react";
import {
  Popover,
  PopoverContent as PopoverContentPrimitive,
  PopoverTrigger,
} from "@ui-sdk/react/popover";
import { cn } from "@/lib/cn";
import { popupPanelClass } from "../ui/Menu";

// shadcn's popover on the UI SDK's, in the app's popup box (`Menu.tsx`).
// The SDK opens, closes and places it, and keeps focus in it.

/** The popup: under its trigger, its left edge on the trigger's, and moved
    back into the window when it would leave it. */
function PopoverContent({
  className,
  side = "bottom",
  align = "start",
  sideOffset = 4,
  collisionPadding = 8,
  ...props
}: Omit<ComponentProps<typeof PopoverContentPrimitive>, "className"> & {
  className?: string;
}) {
  return (
    <PopoverContentPrimitive
      side={side}
      align={align}
      sideOffset={sideOffset}
      collisionPadding={collisionPadding}
      className={cn(popupPanelClass, "text-start text-text-primary", className)}
      {...props}
    />
  );
}

export { Popover, PopoverContent, PopoverTrigger };
