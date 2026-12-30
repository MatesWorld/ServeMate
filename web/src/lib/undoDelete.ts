import { useSyncExternalStore } from "react";
import { toast } from "@ui-sdk/react/toast";

// Hide a model immediately and allow Undo until the delete starts.
const UNDO_TIME = 6150;
/** How many deletes can wait: as many as the toasts that show at once, so
    every Undo can be reached. One more runs the oldest. */
const MOST_WAITING = 3;

type Waiting = {
  /** Deletes the item for real. Settles once it is gone, or has failed. */
  remove: () => Promise<void>;
  /** Takes the delete back. False when the delete runs already. */
  keep: () => boolean;
  /** Whether the real delete runs now. */
  going: boolean;
};

/** The deletes whose Undo is still offered, or that run now, by key. */
const waiting = new Map<string, Waiting>();
let hidden: ReadonlySet<string> = new Set();
const listeners = new Set<() => void>();
const publish = () => {
  hidden = new Set(waiting.keys());
  listeners.forEach((listener) => listener());
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

// A window that closes, or a page that loads again, takes its waiting
// deletes with it: their items stay.

export const deleteKey = (kind: string, id: string | number) => `${kind}:${id}`;

export const useHiddenDeletes = () =>
  useSyncExternalStore(
    subscribe,
    () => hidden,
    () => hidden,
  );

/**
 * Hides the item with `key` and shows a toast with Undo. When Undo's time is
 * over, `run` deletes the item for real; it returns an error's text when it
 * fails, and the item then shows again under an error toast.
 */
export function deleteWithUndo({
  key,
  title,
  undo,
  run,
}: {
  key: string;
  title: string;
  /** The Undo button's text. */
  undo: string;
  run: () => Promise<string | null>;
}) {
  if (waiting.has(key)) return;
  const offered = [...waiting.values()].filter((item) => !item.going);
  if (offered.length >= MOST_WAITING) void offered[0].remove();

  const item: Waiting = {
    going: false,
    keep: () => {
      if (item.going || waiting.get(key) !== item) return false;
      clearTimeout(timer);
      waiting.delete(key);
      publish();
      toast.dismiss(key);
      return true;
    },
    remove: async () => {
      if (item.going || waiting.get(key) !== item) return;
      item.going = true;
      clearTimeout(timer);
      // The item stays hidden until it is gone, so it never shows in between.
      const result = run().catch((error: unknown) => String(error));
      toast.dismiss(key);
      const error = await result;
      waiting.delete(key);
      publish();
      if (error) toast.error(error);
    },
  };
  // The time is counted here: a toast's own time stops while the pointer is
  // on it, while it waits behind others, and while the window is hidden.
  const timer = setTimeout(item.remove, UNDO_TIME);
  waiting.set(key, item);
  publish();
  toast({
    id: key,
    title,
    duration: Infinity,
    // Only Undo or the time ends it: Escape or a swipe would delete early.
    dismissible: false,
    action: { label: undo, onAction: () => void item.keep() },
  });
}

/**
 * Takes back the delete that waits under `key`, as Undo does. For when the
 * user does something else with the item first, such as choosing a model
 * that waits to be deleted. True when a delete waited and is taken back.
 */
export const keepItem = (key: string) => waiting.get(key)?.keep() ?? false;

/** Whether the item with `key` is being deleted right now: too late for
    Undo, and not gone yet. */
export const isBeingDeleted = (key: string) => waiting.get(key)?.going ?? false;
