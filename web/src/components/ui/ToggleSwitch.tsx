import React, { useId } from "react";
import { Switch as SwitchRoot, SwitchThumb } from "@ui-sdk/react/switch";
import { SettingContainer } from "./SettingContainer";

interface ToggleSwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  isUpdating?: boolean;
  label: string;
  description: string;
  /** A short muted line under the label; the switch is described by it. */
  caption?: string;
  grouped?: boolean;
  tooltipPosition?: "top" | "bottom";
}

// A 38×22 capsule: the primary color when on, a quiet neutral when off, so the
// settings that are on lead the list. The thumb stretches toward the other
// side while pressed. Rows that lay out their own label use it directly.
export const Switch: React.FC<
  {
    id?: string;
    checked: boolean;
    onChange: (checked: boolean) => void;
    disabled?: boolean;
  } & Pick<
    React.AriaAttributes,
    "aria-label" | "aria-labelledby" | "aria-describedby"
  >
> = ({ id, checked, onChange, disabled = false, ...aria }) => (
  <SwitchRoot
    id={id}
    checked={checked}
    disabled={disabled}
    onCheckedChange={(next) => onChange(next)}
    className="group relative h-[22px] w-[38px] shrink-0 cursor-pointer rounded-full bg-switch-off transition-colors duration-200 data-checked:bg-action data-disabled:cursor-not-allowed data-disabled:opacity-50"
    {...aria}
  >
    <SwitchThumb className="absolute top-0.5 start-0.5 h-[18px] w-[18px] rounded-full bg-switch-thumb-off shadow-[0_1px_2px_rgba(0,0,0,0.18)] transition-[translate,width] duration-200 group-enabled:group-active:w-[22px] data-checked:translate-x-4 data-checked:bg-action-text data-checked:group-enabled:group-active:translate-x-3 rtl:data-checked:-translate-x-4 rtl:data-checked:group-enabled:group-active:-translate-x-3" />
  </SwitchRoot>
);

/** A settings row: label and description beside a `Switch`. */
export const ToggleSwitch: React.FC<ToggleSwitchProps> = ({
  checked,
  onChange,
  disabled = false,
  isUpdating = false,
  label,
  description,
  caption,
  grouped = false,
  tooltipPosition = "top",
}) => {
  const captionId = useId();
  return (
    <SettingContainer
      title={label}
      description={description}
      caption={caption}
      captionId={captionId}
      grouped={grouped}
      disabled={disabled}
      tooltipPosition={tooltipPosition}
    >
      <Switch
        checked={checked}
        onChange={onChange}
        disabled={disabled || isUpdating}
        aria-label={label}
        aria-describedby={caption ? captionId : undefined}
      />
      {isUpdating && (
        <div className="absolute inset-0 flex items-center justify-center">
          <div className="h-4 w-4 animate-spin rounded-full border-2 border-text-primary border-t-transparent" />
        </div>
      )}
    </SettingContainer>
  );
};
