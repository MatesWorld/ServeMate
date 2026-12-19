import type { ComponentProps } from "react";
import { Toggle as TogglePrimitive } from "@ui-sdk/react/toggle";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "@/lib/cn";

// shadcn's toggle on the UI SDK's, in ServeMate's look: a word on the sunk
// track of a `ToggleGroup`, raised while pressed.

const toggleVariants = cva(
  "inline-flex h-[26px] cursor-pointer items-center justify-center gap-1.5 rounded-sm px-3 text-[13.5px] font-medium whitespace-nowrap text-text-muted transition-colors hover:text-text-secondary data-pressed:bg-surface-raised data-pressed:text-text-primary data-pressed:shadow-soft data-disabled:cursor-not-allowed data-disabled:opacity-40 data-disabled:hover:text-text-muted",
  {
    variants: {
      /** `fill` shares the group's width with the others. */
      width: { fit: "", fill: "flex-1" },
    },
    defaultVariants: { width: "fit" },
  },
);

function Toggle({
  className,
  width,
  ...props
}: Omit<ComponentProps<typeof TogglePrimitive>, "className"> &
  VariantProps<typeof toggleVariants> & { className?: string }) {
  return (
    <TogglePrimitive
      className={cn(toggleVariants({ width }), className)}
      {...props}
    />
  );
}

export { Toggle, toggleVariants };
