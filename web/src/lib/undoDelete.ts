import { useEffect, useRef, useSyncExternalStore } from "react";
import { toast } from "@ui-sdk/react/toast";

// Delete with Undo, for the app and ServeMate's page. A deleted item leaves
// the screen at once and a toast offers Undo. Nothing is really deleted until
// Undo's time is over: no item can be put back as it was (its recording, its
// history, its id), so Undo only shows it again.

/** How long Undo stays. */
export const UNDO_TIME = 6000;
/** How many deletes can wait: as many as the toasts that show at once, so
    every Undo can be reached. One more runs the oldest. */
const MOST_WAITING = 3;

/** How long the news of a closed window may take to arrive. */
const CLOSE_NOTICE = 150;
/** Whether the window is out of sight, with the app still running. */
let outOfSight = false;
/** How many times the window went out of sight. */
let closes = 0;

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
/** Who is told of an item deleted for good, by kind: the lists that may
    still hold it. */
const forgetters = new Map<string, Set<(id: string) => void>>();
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

/** The key of an item that can wait to be deleted, such as `note:<id>`. */
export const deleteKey = (kind: string, id: string | number) => `${kind}:${id}`;

/**
 * The keys of the items that wait to be deleted. A screen leaves these out
 * of what it shows, and takes each out of its list once it is deleted:
 *
 *   const hidden = useHiddenDeletes();
 *   notes.filter((note) => !hidden.has(deleteKey("note", note.id)))
 *   useDeleted("note", (id) => setNotes((all) => all.filter(…)));
 */
export const useHiddenDeletes = () =>
  useSyncExternalStore(
    subscribe,
    () => hidden,
    () => hidden,
  );

/**
 * Calls `forget` with the id of each item of `kind` once it is deleted for
 * good. A list takes the item out here and not when it asked for the delete:
 * the screen that asked may be gone by then, and another one shown.
 */
export function useDeleted(kind: string, forget: (id: string) => void) {
  const latest = useRef(forget);
  latest.current = forget;
  useEffect(() => {
    const told = (id: string) => latest.current(id);
    const all = forgetters.get(kind) ?? new Set();
    forgetters.set(kind, all.add(told));
    return () => void all.delete(told);
  }, [kind]);
}

/**
 * Hides the item with `key` and shows a toast with Undo. When Undo's time is
 * over, `run` deletes the item for real; it returns an error's text when it
 * fails, and the item then shows again under an error toast.
 *
 *   deleteWithUndo({
 *     key: deleteKey("note", note.id),
 *     title: t("…deleted", { name }),
 *     undo: t("…undo"),
 *     run: async () => { … return null; },
 *   });
 */
export function deleteWithUndo({
  key,
  title,
  undo,
  run,
  onKept,
}: {
  key: string;
  /** What the toast says, such as "Deleted “Shopping list”". */
  title: string;
  /** The Undo button's text. */
  undo: string;
  run: () => Promise<string | null>;
  /** Told when the item shows again: Undo took the delete back, or it
      failed. For a list in another window. */
  onKept?: () => void;
}) {
  // Asked for just before the window went out of sight, as by a note that
  // saved first: nothing is deleted behind a window without its Undo.
  if (waiting.has(key) || outOfSight) return;
  const offered = [...waiting.values()].filter((item) => !item.going);
  if (offered.length >= MOST_WAITING) void offered[0].remove();

  let done: Promise<void> | null = null;
  let kept = false;
  const item: Waiting = {
    going: false,
    keep: () => {
      if (done || kept) return false;
      kept = true;
      clearTimeout(timer);
      waiting.delete(key);
      publish();
      toast.dismiss(key);
      onKept?.();
      return true;
    },
    remove: () => {
      if (kept) return Promise.resolve();
      if (done) return done;
      item.going = true;
      clearTimeout(timer);
      // The item stays hidden until it is gone, so it never shows in between.
      done = run()
        .catch((error: unknown) => String(error))
        .then((error) => {
          // The lists drop the item in the same draw that shows it again.
          const [kind, id] = [
            key.split(":", 1)[0],
            key.slice(key.indexOf(":") + 1),
          ];
          if (!error) forgetters.get(kind)?.forEach((forget) => forget(id));
          waiting.delete(key);
          publish();
          if (error) {
            toast.error(error);
            onKept?.();
          }
        });
      toast.dismiss(key);
      return done;
    },
  };
  // The time is counted here: a toast's own time stops while the pointer is
  // on it, while it waits behind others, and while the window is hidden.
  // A window that closes says so a moment late: the delete waits that
  // moment more, and is taken back when the window is out of sight.
  const settle = () => void (outOfSight ? item.keep() : item.remove());
  let timer = setTimeout(() => {
    if (outOfSight) return void item.keep();
    timer = setTimeout(settle, CLOSE_NOTICE);
  }, UNDO_TIME);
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

/** The times that end the toasts of `offerUndo`, by toast id. */
const offers = new Map<string, ReturnType<typeof setTimeout>>();

/**
 * Shows a toast that offers Undo for the same time as a delete's, for a
 * change that is made at once and that `onUndo` takes back, such as a
 * removed hotkey. The time is counted here, as for a delete.
 */
export function offerUndo({
  id,
  title,
  undo,
  onUndo,
}: {
  /** The toast's id, to dismiss it when Undo no longer applies. */
  id: string;
  title: string;
  undo: string;
  onUndo: () => void;
}) {
  clearTimeout(offers.get(id));
  offers.set(
    id,
    setTimeout(() => toast.dismiss(id), UNDO_TIME),
  );
  toast({
    id,
    title,
    duration: Infinity,
    dismissible: false,
    action: { label: undo, onAction: onUndo },
  });
}

/**
 * Takes back the delete that waits under `key`, as Undo does. For when the
 * user does something else with the item first, such as choosing a model
 * that waits to be deleted. True when a delete waited and is taken back.
 */
export const keepItem = (key: string) => waiting.get(key)?.keep() ?? false;

/**
 * Takes back every delete that waits, and starts none until the window is
 * back. For when the window goes out of sight while it keeps running: Undo
 * is out of reach then, so nothing is deleted behind it.
 */
export const keepAllItems = () => {
  outOfSight = true;
  closes += 1;
  [...waiting.values()].forEach((item) => item.keep());
};

/** For when the window shows again: deletes can be asked for again. */
export const windowIsBack = () => void (outOfSight = false);

/**
 * How many times the window went out of sight. A delete that does
 * something first, such as saving a note, reads this before and after, and
 * stops when it changed: its Delete was pressed before the window closed.
 */
export const windowCloses = () => closes;

/** Whether the item with `key` is being deleted right now: too late for
    Undo, and not gone yet. */
export const isBeingDeleted = (key: string) => waiting.get(key)?.going ?? false;

/**
 * Runs the deletes of one kind that wait, and settles when they are done.
 * For before an item of that kind is added or renamed: a new item with the
 * name of one that waits would be refused as a duplicate.
 */
export const finishDeletes = (kind: string) =>
  Promise.all(
    [...waiting]
      .filter(([key]) => key.startsWith(`${kind}:`))
      .map(([, item]) => item.remove()),
  );
