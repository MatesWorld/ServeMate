import React from "react";
import { ModalFrame } from "../ui/ModalFrame";

export const ModalPanel = ModalFrame;

/**
 * Input fields: 8px corners and a hairline that turns to the accent,
 * with a soft halo, on focus without shifting the field.
 */
export const fieldChrome =
  "field-chrome rounded-md bg-surface-field transition-shadow";

/** Field label: 14pt medium, secondary. */
export const FieldLabel: React.FC<{
  htmlFor: string;
  children: React.ReactNode;
}> = ({ htmlFor, children }) => (
  <label
    htmlFor={htmlFor}
    className="text-caption font-medium text-text-secondary"
  >
    {children}
  </label>
);

/** Overlay and sheet titles: heading-3 (22pt bold, tight). */
export const ModalTitle: React.FC<{
  id: string;
  children: React.ReactNode;
}> = ({ id, children }) => (
  <h2 id={id} className="text-heading-3 text-text-primary">
    {children}
  </h2>
);

type ButtonProps = React.ButtonHTMLAttributes<HTMLButtonElement> & {
  size?: "regular" | "compact";
};

/** Primary actions: a sharp box in the action colour, darker while pressed. A
    leading icon gets less padding on its side than the text does. */
export const PrimaryButton: React.FC<ButtonProps> = ({
  className = "",
  size = "regular",
  ...props
}) => (
  <button
    type="button"
    className={`cursor-pointer inline-flex items-center justify-center gap-1.5 rounded-md bg-action ${size === "compact" ? "min-h-[30px] px-3 py-1 text-caption font-medium has-[>svg:first-child]:ps-2.5" : "min-h-9 px-5 py-1.5 text-button has-[>svg:first-child]:ps-4"} text-action-text transition-[background-color,scale] duration-100 hover:bg-action-pressed active:bg-action-pressed active:scale-[0.97] disabled:cursor-not-allowed disabled:bg-surface-hover-tile disabled:text-text-muted disabled:active:scale-100 ${className}`}
    {...props}
  />
);

/** A destructive confirmation: the same box filled with the error red. */
export const DangerButton: React.FC<ButtonProps> = ({
  className = "",
  size = "regular",
  ...props
}) => (
  <button
    type="button"
    className={`cursor-pointer inline-flex items-center justify-center gap-1.5 rounded-md bg-error ${size === "compact" ? "min-h-[30px] px-3 py-1 text-caption font-medium" : "min-h-9 px-5 py-1.5 text-button"} text-text-on-error transition-[opacity,scale] duration-100 hover:opacity-90 active:scale-[0.97] disabled:cursor-not-allowed disabled:opacity-40 disabled:active:scale-100 ${className}`}
    {...props}
  />
);

/** The quiet companion: a surface-coloured box with a hairline ring. */
export const SecondaryButton: React.FC<ButtonProps> = ({
  className = "",
  size = "regular",
  ...props
}) => (
  <button
    type="button"
    className={`cursor-pointer rounded-md border border-border-strong bg-surface-raised ${size === "compact" ? "min-h-[30px] px-3 py-[3px] text-caption font-medium" : "min-h-9 px-5 py-[5px] text-button"} text-text-primary transition-[background-color,scale] duration-100 hover:bg-overlay-hover active:scale-[0.97] disabled:cursor-not-allowed disabled:opacity-40 disabled:active:scale-100 ${className}`}
    {...props}
  />
);

export const modalIconButtonClass =
  "flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-md border border-border bg-surface-raised text-text-primary transition-[background-color,scale] duration-100 hover:bg-overlay-hover active:scale-[0.94] disabled:cursor-not-allowed disabled:opacity-40 disabled:active:scale-100";

/** The 32pt square utility tile (8px corners, hairline): a modal's close
    control, or a row's "more" button. */
export const ModalIconButton = React.forwardRef<
  HTMLButtonElement,
  React.ButtonHTMLAttributes<HTMLButtonElement>
>(({ className = "", children, ...props }, ref) => (
  <button
    ref={ref}
    type="button"
    className={`${modalIconButtonClass} ${className}`}
    {...props}
  >
    {children}
  </button>
));
ModalIconButton.displayName = "ModalIconButton";
