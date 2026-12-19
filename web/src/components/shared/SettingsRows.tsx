import type { ReactNode } from "react";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
} from "../shadcn/select";

// The rows of the AI models settings, shared by the app's AI Models screen
// and ServeMate's page, so the two look and behave the same. They are drawn
// from what they are given: every word on them is passed in.
//
//   <Group>
//     <Setting row={<Row title="Cleanup">…</Row>}>
//       <Row sub title="Writing style">…</Row>
//     </Setting>
//     <DeviceRow icon={…} name="iPhone" about="Active now">…</DeviceRow>
//   </Group>

/** A raised card of rows, parted by hairlines. */
export function Group({ children }: { children: ReactNode }) {
  return (
    <div className="rounded-lg border border-border bg-surface-raised px-4 py-1">
      <div className="divide-y divide-border">{children}</div>
    </div>
  );
}

/**
 * One row: its name on the left and its control at the right edge. Every
 * control is as wide as the others (`CONTROL_WIDTH`), so they all end on one
 * line. `caption` goes under the control, at the same edge. `sub` is a
 * setting of the row above: no line between them, and a quieter, indented
 * name. Settings search finds the row by its name (`data-setting-row`).
 */
export function Row({
  title,
  caption,
  sub = false,
  children,
}: {
  title: ReactNode;
  caption?: ReactNode;
  sub?: boolean;
  children: ReactNode;
}) {
  return (
    <div
      data-setting-row
      className={`flex flex-col justify-center ${sub ? "min-h-10 py-1" : "min-h-12 py-1.5"}`}
    >
      {/* On a narrow window the control goes under its name. */}
      <div className="flex flex-wrap items-center justify-end gap-x-2.5 gap-y-1">
        <h3
          className={`min-w-24 flex-1 ${
            sub
              ? "ps-3.5 text-caption text-text-secondary"
              : "text-body-sm font-medium text-text-primary"
          }`}
        >
          {title}
        </h3>
        {children}
      </div>
      {caption && (
        <p className="mt-1 text-end text-[13px] text-text-muted">{caption}</p>
      )}
    </div>
  );
}

/** A row and the rows of its own settings under it, as one part of a
    group: the group's lines go around them both. */
export function Setting({
  row,
  children,
}: {
  row: ReactNode;
  children?: ReactNode;
}) {
  return (
    <div>
      {row}
      {children && <div className="-mt-1.5 pb-2">{children}</div>}
    </div>
  );
}

/** The square a device's icon sits on. */
export const deviceTileClass =
  "flex h-[34px] w-[34px] shrink-0 items-center justify-center rounded-md bg-surface-sunk text-text-secondary";

/** A device that uses the models: its icon, its name, `about` it under
    that, and its action (`children`) at the right edge. */
export function DeviceRow({
  icon,
  name,
  about,
  children,
}: {
  icon: ReactNode;
  name: string;
  about: string;
  children: ReactNode;
}) {
  return (
    // On a narrow window the action goes under the name, which stays read.
    <div className="flex min-h-12 flex-wrap items-center justify-end gap-x-3.5 gap-y-1.5 py-1.5">
      <span className={deviceTileClass}>{icon}</span>
      <div className="min-w-24 flex-1">
        <div className="truncate text-body-sm font-medium text-text-primary">
          {name}
        </div>
        <div className="mt-0.5 truncate text-[13px] text-text-muted">
          {about}
        </div>
      </div>
      {children}
    </div>
  );
}

/** A dropdown of a few choices, the width of every row's control. */
export function Picker<Value extends string>({
  label,
  options,
  disabled = false,
  value,
  onChange,
}: {
  /** What the picker chooses, for a screen reader and an agent. */
  label: string;
  disabled?: boolean;
  options: { value: Value; label: string }[];
  value: Value | null;
  onChange: (value: Value) => void;
}) {
  const chosen = options.find((option) => option.value === value);
  return (
    <Select
      disabled={disabled}
      value={value}
      onValueChange={(next) => {
        // The value is one of `options`.
        if (next !== null && next !== value) onChange(next as Value);
      }}
    >
      <SelectTrigger aria-label={label}>{chosen?.label ?? value}</SelectTrigger>
      <SelectContent>
        {options.map((option) => (
          <SelectItem
            key={option.value}
            value={option.value}
            label={option.label}
          >
            {option.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
