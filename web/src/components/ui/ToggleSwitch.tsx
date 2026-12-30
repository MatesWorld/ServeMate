import type React from "react";
import { Switch as SwitchRoot, SwitchThumb } from "@ui-sdk/react/switch";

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
    className="group relative h-[22px] w-[38px] shrink-0 cursor-pointer rounded-full bg-switch-off transition-colors duration-200 data-checked:bg-switch-on data-disabled:cursor-not-allowed data-disabled:opacity-50"
    {...aria}
  >
    <SwitchThumb className="absolute top-0.5 start-0.5 h-[18px] w-[18px] rounded-full bg-switch-thumb-off shadow-soft transition-[translate,width] duration-200 group-enabled:group-active:w-[22px] data-checked:translate-x-4 data-checked:bg-switch-thumb-on data-checked:group-enabled:group-active:translate-x-3 rtl:data-checked:-translate-x-4 rtl:data-checked:group-enabled:group-active:-translate-x-3" />
  </SwitchRoot>
);
