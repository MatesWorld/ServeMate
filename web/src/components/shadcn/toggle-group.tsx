import { createContext, useContext, type ComponentProps } from "react";
import {
  ToggleGroup as ToggleGroupPrimitive,
  Toggle as TogglePrimitive,
} from "@ui-sdk/react/toggle";
import type { VariantProps } from "class-variance-authority";
import { cn } from "@/lib/cn";
import { toggleVariants } from "./toggle";

// shadcn's toggle group on the UI SDK's, in ServeMate's look: words side by
// side on a sunk track, the pressed one raised. The SDK gives one tab stop
// and the arrow keys between them.
//
//   <ToggleGroup aria-label="Speed" value={["normal"]} deselectable={false}
//     onValueChange={…}>
//     <ToggleGroupItem value="normal">Normal</ToggleGroupItem>
//   </ToggleGroup>

type Width = VariantProps<typeof toggleVariants>["width"];
const GroupWidth = createContext<Width>("fit");

function ToggleGroup({
  className,
  width = "fit",
  ...props
}: Omit<ComponentProps<typeof ToggleGroupPrimitive>, "className"> & {
  className?: string;
  /** `fill` shares the group's width among its toggles. */
  width?: Width;
}) {
  return (
    <GroupWidth.Provider value={width}>
      <ToggleGroupPrimitive
        className={cn(
          "inline-flex shrink-0 gap-0.5 rounded-md bg-surface-sunk p-[3px]",
          className,
        )}
        {...props}
      />
    </GroupWidth.Provider>
  );
}

function ToggleGroupItem({
  className,
  ...props
}: Omit<ComponentProps<typeof TogglePrimitive>, "className"> & {
  className?: string;
}) {
  const width = useContext(GroupWidth);
  return (
    <TogglePrimitive
      className={cn(toggleVariants({ width }), className)}
      {...props}
    />
  );
}

export { ToggleGroup, ToggleGroupItem };
