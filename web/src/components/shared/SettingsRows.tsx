import type { ReactNode } from "react";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
} from "../shadcn/select";

export function Group({
  title,
  children,
}: {
  title?: string;
  children: ReactNode;
}) {
  return (
    <section>
      {title && (
        <h3 className="px-1 pb-2 text-eyebrow text-text-muted">{title}</h3>
      )}
      <div className="divide-y divide-border rounded-lg border border-border bg-surface-raised px-4">
        {children}
      </div>
    </section>
  );
}

/** One setting, with any explanation directly below its name. */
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
      className={`flex flex-wrap items-center justify-end gap-x-5 gap-y-1 ${
        caption ? "py-3" : sub ? "min-h-10 py-1" : "min-h-11 py-[5px]"
      }`}
    >
      <div
        className={`min-w-24 flex-1 [overflow-wrap:anywhere] ${sub ? "ps-3.5 text-text-secondary" : "text-text-primary"}`}
      >
        <h4 className="text-caption">{title}</h4>
        {caption && (
          <p className="text-supporting text-text-secondary">{caption}</p>
        )}
      </div>
      {children}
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
      {children && <div className="not-empty:pb-2">{children}</div>}
    </div>
  );
}

/** The square a device's icon sits on. */
export const deviceTileClass =
  "flex size-8 shrink-0 items-center justify-center rounded-md bg-surface-sunk text-text-secondary";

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
    <div
      data-setting-row
      className="flex flex-wrap items-center justify-end gap-x-3 gap-y-1.5 py-3"
    >
      <span className={deviceTileClass}>{icon}</span>
      <div className="min-w-24 flex-1">
        <h4 className="truncate text-caption text-text-primary">{name}</h4>
        <div className="truncate text-supporting text-text-secondary">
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
