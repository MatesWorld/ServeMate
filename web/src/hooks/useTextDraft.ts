import { useRef, useState, type ChangeEvent, type KeyboardEvent } from "react";

/** Follow saved values until the owner edits. A reply can release only the
    edit that sent it, even if the owner has since typed the same text again. */
export function useTextDraft(
  saved: string,
  write: (value: string) => Promise<boolean>,
) {
  const [edit, setEdit] = useState<{ value: string }>();
  const pending = useRef<{ edit: typeof edit; done: Promise<boolean> } | null>(null);

  async function save() {
    if (!edit || edit === pending.current?.edit) return;
    if (!pending.current && edit.value === saved) {
      setEdit(undefined);
      return;
    }
    // Enter followed by another edit and blur must save in that order.
    const previous = pending.current;
    const send = () => write(edit.value);
    const done = previous ? previous.done.then(send) : send();
    pending.current = { edit, done };
    const ok = await done;
    if (pending.current?.edit === edit) pending.current = null;
    if (ok) setEdit((current) => (current === edit ? undefined : current));
  }

  return {
    value: edit?.value ?? saved,
    onChange: (event: ChangeEvent<HTMLInputElement>) =>
      setEdit({ value: event.target.value }),
    onBlur: save,
    onKeyDown(event: KeyboardEvent<HTMLInputElement>) {
      if (event.key === "Enter") save();
      if (event.key === "Escape") setEdit(undefined);
    },
  };
}
