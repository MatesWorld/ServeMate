import { useRef, type ReactNode, type RefObject } from "react";
import { Dialog, DialogBackdrop, DialogContent } from "@ui-sdk/react/dialog";
import { useExitAnimation } from "../../hooks/useExitAnimation";

/**
 * Shared modal presentation and motion. It is open while it is mounted. The
 * UI SDK's dialog keeps focus inside, closes on Escape or a press outside,
 * stacks nested modals and returns focus to the opener.
 */
export function ModalFrame({
  labelledBy,
  describedBy,
  onDismiss,
  dismissible = true,
  closeOnBackdrop = true,
  initialFocusRef,
  width = 480,
  padded = true,
  className = "",
  children,
}: {
  labelledBy: string;
  describedBy?: string;
  onDismiss: () => void;
  dismissible?: boolean;
  closeOnBackdrop?: boolean;
  initialFocusRef?: RefObject<HTMLElement | null>;
  width?: number;
  /** False lays the children edge to edge, for panels with their own layout. */
  padded?: boolean;
  className?: string;
  children: ReactNode;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const attachPanel = useExitAnimation(panel);
  // Captured before React's autoFocus moves focus into a newly mounted editor.
  const opener = useRef(document.activeElement);
  const attachBackdrop = useExitAnimation<HTMLDivElement>();
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onDismiss();
      }}
      dismissible={dismissible}
      closeOnOutsidePress={closeOnBackdrop}
      // On the page's root, as a nested modal stays inside its parent.
      container={document.body}
    >
      <DialogBackdrop
        ref={attachBackdrop}
        className="modal-backdrop fixed inset-0 bg-black/[0.32]"
      />
      <DialogContent
        ref={attachPanel}
        aria-labelledby={labelledBy}
        aria-describedby={describedBy}
        // The asked-for element, else one that took focus as it mounted (an
        // editor's first field), else the panel itself.
        initialFocus={() =>
          initialFocusRef?.current ??
          (panel.current?.contains(document.activeElement)
            ? (document.activeElement as HTMLElement)
            : panel.current)
        }
        finalFocus={() =>
          opener.current instanceof HTMLElement ? opener.current : null
        }
        style={{ width }}
        className={`modal-panel fixed inset-0 m-auto flex max-w-[calc(100vw-3rem)] max-h-[calc(100dvh-3rem)] flex-col ${padded ? "gap-6 overflow-y-auto p-6" : "overflow-hidden"} rounded-xl border border-border bg-modal text-start text-text-primary shadow-lifted outline-none ${className}`}
      >
        {children}
      </DialogContent>
    </Dialog>
  );
}
