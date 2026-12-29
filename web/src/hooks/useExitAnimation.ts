import {
  useCallback,
  useRef,
  type MutableRefObject,
  type RefObject,
} from "react";

/** How long a leaving copy may stay if its animation never reports an end. */
const LEAVE_TIMEOUT_MS = 400;

/**
 * Lets a modal animate out. A modal is open while it is mounted, and React
 * removes a closed one at once, so there is nothing left to animate; this
 * leaves a lifeless copy in its place, marked `data-leaving`, for the exit
 * animation in `motion.css` to play on. The real modal, its focus handling
 * and its state are gone the moment it closes, so closing never makes the
 * user wait.
 *
 * Attach the returned ref to the element to copy, which must be positioned by
 * its own styles. Pass the element's own ref, if it has one, to have it
 * filled as well.
 */
export function useExitAnimation<T extends HTMLElement>(
  own?: RefObject<T | null>,
) {
  const current = useRef<T | null>(null);
  return useCallback(
    (node: T | null) => {
      // React detaches the ref before it removes the element, so the element
      // is still laid out here and its copy lands on the same pixels.
      if (!node && current.current) leave(current.current);
      current.current = node;
      if (own) (own as MutableRefObject<T | null>).current = node;
    },
    [own],
  );
}

function leave(node: HTMLElement) {
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  // Nothing to fade if it never became visible (a tooltip still in its delay).
  const { opacity } = getComputedStyle(node);
  if (opacity === "0") return;

  const ghost = node.cloneNode(true) as HTMLElement;
  // A copy carries the markup but not what the user did since: typed text,
  // ticked boxes, canvas drawings and scroll offsets are copied over by hand.
  const originals = node.querySelectorAll("*");
  const copies = ghost.querySelectorAll("*");
  const scrolled: [Element, number][] = [];
  if (node.scrollTop) scrolled.push([ghost, node.scrollTop]);
  originals.forEach((original, index) => {
    const copy = copies[index];
    if (
      (original instanceof HTMLInputElement && original.type !== "file") ||
      original instanceof HTMLTextAreaElement ||
      original instanceof HTMLSelectElement
    ) {
      (copy as typeof original).value = original.value;
      if (original instanceof HTMLInputElement)
        (copy as HTMLInputElement).checked = original.checked;
    }
    if (
      original instanceof HTMLCanvasElement &&
      original.width &&
      original.height
    )
      (copy as HTMLCanvasElement).getContext("2d")?.drawImage(original, 0, 0);
    if (original.scrollTop) scrolled.push([copy, original.scrollTop]);
    // Keep the copy out of the way of anything that looks elements up.
    for (const name of ["id", "role", "aria-modal"]) copy.removeAttribute(name);
  });
  ghost.removeAttribute("id");
  ghost.removeAttribute("role");
  ghost.setAttribute("aria-hidden", "true");
  ghost.setAttribute("data-leaving", "");
  ghost.inert = true;
  ghost.style.opacity = opacity;

  // Beside the original, so a popup that opens as this one closes stays on top.
  node.before(ghost);
  for (const [element, top] of scrolled) element.scrollTop = top;
  const remove = () => ghost.remove();
  ghost.addEventListener("animationend", (event) => {
    if (event.target === ghost) remove();
  });
  setTimeout(remove, LEAVE_TIMEOUT_MS);
  queueMicrotask(() => {
    // Still there afterwards: the element was only re-attached, not closed.
    if (node.isConnected) return remove();
    // The UI SDK shows popups in the browser's top layer, above the page. A
    // copy starts outside it, so it joins the top layer to stay in view. It
    // waits for the popup to be gone, so focus returns to the opener first.
    if (ghost.popover) {
      ghost.popover = "manual";
      ghost.showPopover();
      for (const [element, top] of scrolled) element.scrollTop = top;
    }
  });
}
