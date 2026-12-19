import { useState } from "react";
import { Textarea } from "@ui-sdk/react/textarea";
import { toast } from "@ui-sdk/react/toast";
import { fieldChrome } from "@/components/shared/dialogChrome";
import { Button } from "@/components/shadcn/button";
import { Segmented, Window } from "./parts";
import {
  change,
  STYLES,
  styleInUse,
  type Instructions,
  type Status,
  type Style,
} from "./server";

const PARTS = ["base", ...STYLES.map(([id]) => id)] as const;

/** The mark on a text the owner changed. */
const Edited = () => (
  <i
    title="Edited"
    aria-label="Edited"
    className="h-1.5 w-1.5 shrink-0 rounded-full bg-text-primary"
  />
);

/**
 * The Cleanup instructions window: what a chat model is told to do with a
 * dictation, once for every writing style, and one text per style. The
 * owner's words take the place of the server's own, for every device that
 * uses this server.
 */
export function InstructionsWindow({
  status,
  onClose,
}: {
  status: Status;
  onClose: () => void;
}) {
  const own = status.own_instructions;
  const saved = Object.fromEntries(
    PARTS.map((part) => [part, status.instructions[part] ?? own[part]]),
  ) as Instructions<string>;
  const [draft, setDraft] = useState(saved);
  const [style, setStyle] = useState<Style>(styleInUse(status));
  const dirty = PARTS.some((part) => draft[part].trim() !== saved[part]);
  const changed = PARTS.some((part) => draft[part].trim() !== own[part]);
  const field = `${fieldChrome} block w-full resize-y px-3 py-2.5 text-caption text-text-primary outline-none`;
  const edited = (part: (typeof PARTS)[number]) =>
    draft[part].trim() !== own[part] && <Edited />;

  return (
    <Window title="Cleanup instructions" width={620} onClose={onClose}>
      <div className="min-h-0 overflow-y-auto p-1">
        <label
          htmlFor="for-every-style"
          className="mb-1.5 flex min-h-[30px] items-center gap-2 text-caption font-medium"
        >
          For every style
          {edited("base")}
        </label>
        <Textarea
          id="for-every-style"
          rows={7}
          className={field}
          value={draft.base}
          onChange={(event) => setDraft({ ...draft, base: event.target.value })}
        />
        <div className="mt-3.5 mb-1.5 flex min-h-[30px] flex-wrap items-center justify-between gap-2">
          <span id="for-one-style" className="text-caption font-medium">
            For one style
          </span>
          <Segmented
            label="Writing style"
            value={style}
            onChange={setStyle}
            options={STYLES.map(([value, label]) => ({
              value,
              label: (
                <>
                  {label}
                  {edited(value)}
                </>
              ),
            }))}
          />
        </div>
        <Textarea
          aria-labelledby="for-one-style"
          rows={2}
          className={field}
          value={draft[style]}
          onChange={(event) =>
            setDraft({ ...draft, [style]: event.target.value })
          }
        />
      </div>
      <div className="flex shrink-0 items-center gap-2">
        {changed && (
          <Button
            variant="link"
            size="inline"
            className="-ms-1.5"
            onClick={() => setDraft(own)}
          >
            Reset to the original
          </Button>
        )}
        <span className="me-auto" />
        <Button onClick={onClose}>Cancel</Button>
        <Button
          variant="primary"
          disabled={!dirty}
          onClick={async () => {
            if (!(await change({ instructions: draft }))) return;
            toast.success("Instructions saved");
            onClose();
          }}
        >
          Save
        </Button>
      </div>
    </Window>
  );
}
