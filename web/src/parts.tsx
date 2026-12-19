// The page's own building blocks: the app's own look (DESIGN.md), on the
// shadcn components (`src/components/shadcn`), so a person and an agent (see
// `main.tsx`) can both use them. The rows are the app's own
// (`SettingsRows`), so the AI models settings look the same in both.

import { useId, type ReactNode, type SVGProps } from "react";
import { XmarkIcon } from "@/components/icons/sf";
import { Button } from "@/components/shadcn/button";
import { ToggleGroup, ToggleGroupItem } from "@/components/shadcn/toggle-group";
import { ModalTitle } from "@/components/shared/dialogChrome";
import { CONTROL_WIDTH } from "@/components/shared/ModelDropdown";
import { ModalFrame } from "@/components/ui/ModalFrame";

// Icons the app has no glyph for, on a 20 grid --------------------------------

const drawn = (path: ReactNode) =>
  function Icon({
    size = 17,
    ...props
  }: SVGProps<SVGSVGElement> & { size?: number }) {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 20 20"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
        style={{ flexShrink: 0 }}
        {...props}
      >
        {path}
      </svg>
    );
  };

export const PhoneIcon = drawn(
  <>
    <rect x="5.5" y="2" width="9" height="16" rx="2.2" />
    <path d="M9 15h2" />
  </>,
);
export const ComputerIcon = drawn(
  <>
    <rect x="3.5" y="4" width="13" height="9" rx="1.5" />
    <path d="M1.5 16h17" />
  </>,
);
export const BoltIcon = drawn(<path d="M11 2.5 5 11h4.5L9 17.5 15 9h-4.5z" />);
export const ScanIcon = drawn(
  <path d="M3 7V4.5A1.5 1.5 0 0 1 4.5 3H7M13 3h2.5A1.5 1.5 0 0 1 17 4.5V7M17 13v2.5a1.5 1.5 0 0 1-1.5 1.5H13M7 17H4.5A1.5 1.5 0 0 1 3 15.5V13" />,
);

// Layout --------------------------------------------------------------------

/** The small heading over a group of rows. */
export function Eyebrow({ children }: { children: ReactNode }) {
  return (
    <h2 className="mx-1 mt-6 mb-2 text-eyebrow text-text-muted first:mt-0">
      {children}
    </h2>
  );
}

/** A window over the page. */
export function Window({
  title,
  width,
  onClose,
  children,
}: {
  title: string;
  width: number;
  onClose: () => void;
  children: ReactNode;
}) {
  const titleId = useId();
  return (
    <ModalFrame
      labelledBy={titleId}
      onDismiss={onClose}
      width={width}
      className="!gap-4 !p-5"
    >
      <div className="flex shrink-0 items-center gap-2">
        <div className="me-auto min-w-0">
          <ModalTitle id={titleId}>{title}</ModalTitle>
        </div>
        <Button variant="icon" size="icon" aria-label="Close" onClick={onClose}>
          <XmarkIcon />
        </Button>
      </div>
      {children}
    </ModalFrame>
  );
}

// Choices -------------------------------------------------------------------

/** A choice between a few words, side by side. `fill` makes it the width
    of every row's control. */
export function Segmented<Value extends string>({
  label,
  options,
  value,
  onChange,
  fill = false,
}: {
  label: string;
  options: { value: Value; label: ReactNode; disabled?: boolean }[];
  value: Value;
  onChange: (value: Value) => void;
  fill?: boolean;
}) {
  return (
    <ToggleGroup
      aria-label={label}
      value={[value]}
      deselectable={false}
      onValueChange={(next) => {
        // One is always pressed: the values are those of `options`.
        const picked = next[0] as Value | undefined;
        if (picked !== undefined && picked !== value) onChange(picked);
      }}
      width={fill ? "fill" : "fit"}
      style={fill ? { width: CONTROL_WIDTH } : undefined}
    >
      {options.map((option) => (
        <ToggleGroupItem
          key={option.value}
          value={option.value}
          disabled={option.disabled}
        >
          {option.label}
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  );
}
