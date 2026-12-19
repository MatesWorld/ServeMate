import type { ComponentProps } from "react";
import { Button as ButtonPrimitive } from "@ui-sdk/react/button";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "@/lib/cn";

// shadcn's button on the UI SDK's, in ServeMate's look:
// a flat box with 8px corners, a weight-500 label, and a slight press.

const buttonVariants = cva(
  "inline-flex shrink-0 cursor-pointer items-center justify-center gap-1.5 rounded-md font-medium whitespace-nowrap transition-[background-color,color,scale] duration-100 active:scale-[0.97] data-disabled:cursor-not-allowed data-disabled:opacity-40 data-disabled:active:scale-100 data-pending:opacity-60",
  {
    variants: {
      variant: {
        /** The one main action of a window or a card. */
        primary:
          "bg-action text-action-text hover:bg-action-pressed active:bg-action-pressed",
        /** The quiet companion: a raised box with a hairline. */
        secondary:
          "border border-border-strong bg-surface-raised text-text-primary hover:bg-overlay-hover",
        /** A 32pt square tile for one icon, such as a window's Close. */
        icon: "border border-border bg-surface-raised text-text-primary hover:bg-overlay-hover active:scale-[0.94]",
        /** No box until the pointer is on it: an icon or a line inside a
            popup. Its size comes from `className`. */
        ghost:
          "text-text-muted hover:bg-surface-hover hover:text-text-primary active:scale-100",
        /** Words alone, for an action that is rarely the point. */
        link: "font-normal text-text-muted hover:text-text-primary active:scale-100",
      },
      size: {
        /** A button inside a row or a card. */
        compact: "min-h-[30px] px-3 py-1 text-caption",
        /** A row's control: as wide as every row's control
            (`CONTROL_WIDTH`), so they all end on one line. */
        row: "min-h-[30px] w-[172px] px-3 py-1 text-caption",
        icon: "size-8 p-0",
        /** For `ghost`: sized by `className`. */
        none: "",
        /** For `link`: no box to speak of. */
        inline: "rounded-sm px-1.5 py-0.5 text-[13px]",
      },
    },
    defaultVariants: { variant: "secondary", size: "compact" },
  },
);

/**
 *   <Button size="row" onClick={add}>Add</Button>
 *   <Button variant="link" size="inline" onClick={skip}>Skip</Button>
 */
function Button({
  className,
  variant,
  size,
  ...props
}: Omit<ComponentProps<typeof ButtonPrimitive>, "className"> &
  VariantProps<typeof buttonVariants> & { className?: string }) {
  return (
    <ButtonPrimitive
      className={cn(buttonVariants({ variant, size }), className)}
      {...props}
    />
  );
}

export { Button };
