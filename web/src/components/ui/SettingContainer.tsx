import React from "react";
import { InfoTooltip } from "./Tooltip";

const horizontalRowClasses = (grouped: boolean) =>
  grouped
    ? "flex items-center justify-between min-h-12 px-4 p-2"
    : "flex items-center justify-between min-h-12 px-4 p-2 rounded-lg border border-border";

interface SettingContainerProps {
  title: string;
  description: string;
  /** A short muted line under the title, for a plain row. */
  caption?: React.ReactNode;
  captionId?: string;
  children: React.ReactNode;
  grouped?: boolean;
  disabled?: boolean;
  tooltipPosition?: "top" | "bottom";
}

export const SettingContainer: React.FC<SettingContainerProps> = ({
  title,
  description,
  caption,
  captionId,
  children,
  grouped = false,
  disabled = false,
  tooltipPosition = "top",
}) => {
  // Every row carries `data-setting-row` so Settings search can find it by
  // its title (see revealSettingRow).
  // No description → plain native-style row: 44pt min height, 15pt medium
  // title (and any caption under it), control trailing. Grouped rows carry no
  // side padding of their own; the SettingsGroup card provides it so dividers
  // render inset.
  if (!description) {
    return (
      <div
        data-setting-row
        className={
          grouped
            ? "flex min-h-11 items-center justify-between gap-4 py-1.5"
            : horizontalRowClasses(grouped)
        }
      >
        <div className={`min-w-0 ${disabled ? "opacity-50" : ""}`}>
          <h3 className="text-[15px] font-medium text-text-primary">{title}</h3>
          {caption && (
            <p id={captionId} className="mt-0.5 text-[13px] text-text-muted">
              {caption}
            </p>
          )}
        </div>
        <div className="relative shrink-0">{children}</div>
      </div>
    );
  }

  // Horizontal layout (default)
  const horizontalContainerClasses = horizontalRowClasses(grouped);

  return (
    <div data-setting-row className={horizontalContainerClasses}>
      <div className="max-w-2/3">
        <div className="flex items-center gap-2">
          <h3 className={`text-sm font-medium ${disabled ? "opacity-50" : ""}`}>
            {title}
          </h3>
          <InfoTooltip position={tooltipPosition}>
            <p className="text-center text-sm leading-relaxed">{description}</p>
          </InfoTooltip>
        </div>
      </div>
      <div className="relative">{children}</div>
    </div>
  );
};
