import {
  Toast,
  ToastAction,
  ToastDescription,
  ToastRegion,
  ToastTitle,
  type ToastType,
} from "@ui-sdk/react/toast";
import { CheckmarkIcon, SpinnerIcon, WarningSmallIcon } from "./icons/sf";

const icon = (type: ToastType) =>
  type === "success" ? (
    <CheckmarkIcon className="shrink-0 text-accent" />
  ) : type === "error" || type === "warning" ? (
    <WarningSmallIcon className="shrink-0 text-error" />
  ) : type === "loading" ? (
    <SpinnerIcon className="shrink-0 animate-spin text-text-muted" />
  ) : null;

/**
 * Where the app's toasts show: a short column in the bottom corner, above
 * every modal. Mounted once per window; call `toast()` from
 * `@ui-sdk/react/toast` anywhere to show one.
 */
export function AppToaster() {
  return (
    <ToastRegion side="bottom" align="end" maxVisible={3} className="toasts">
      {() => (
        <Toast className="toast flex items-center gap-3 rounded-xl border border-border bg-surface-raised px-4 py-3 text-caption text-text-primary shadow-lifted">
          {(state) => (
            <>
              {icon(state.type)}
              <div className="min-w-0 flex-1">
                <ToastTitle className="font-medium" />
                <ToastDescription className="text-text-secondary" />
              </div>
              <ToastAction className="cursor-pointer rounded-md border border-border bg-surface-raised px-3.5 py-1 text-caption font-medium whitespace-nowrap hover:bg-surface-hover" />
            </>
          )}
        </Toast>
      )}
    </ToastRegion>
  );
}
