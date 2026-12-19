import {
  Fragment,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import {
  CheckmarkIcon,
  ChevronRightIcon,
  DownloadIcon,
  ExternalLinkIcon,
  TrashIcon,
  XmarkIcon,
} from "../icons/sf";
import { Button } from "../shadcn/button";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectSeparator,
  SelectTrigger,
} from "../shadcn/select";

// The model dropdown of the AI model settings, shared by the app and
// ServeMate's page. It is drawn from what it is given: it asks nothing of
// either, and every word on it is passed in, so the app can translate it.

/** The width of every control in a settings row. */
export const CONTROL_WIDTH = 172;
/** The widths of the dropdown's panes: the list, at least as wide as the
    trigger with the popup's own border, and wider for a long name; the
    model's details; and what more the details can show. */
const LIST = CONTROL_WIDTH - 1;
const DETAILS = 216;
const EXTRA = 220;
/** How long the pointer rests on a model before the details are its own. */
const REST = 120;

/** What the end of a model's row shows: a tick for the one in use, a
    download mark for one not here yet, how far its download is, 0 to 1, or
    a link mark for a row that opens a page. */
export type ModelMark = "in-use" | "download" | "opens" | number | null;
/** A word beside a model's name: "New", or "Deprecated" (`warn`). */
export type ModelTag = { text: string; warn?: boolean };
export type ModelChoice = {
  id: string;
  name: string;
  mark?: ModelMark;
  tag?: ModelTag;
};
/** The list, in groups. A group without a label has a line above it. */
export type ModelChoices = { label?: string; items: ModelChoice[] }[];

/** The third pane, beside the details: open while asked for, until the
    dropdown closes. */
export type Extra = { open: boolean; show: () => void; toggle: () => void };

export const percent = (part: number) => `${Math.floor(part * 100)}%`;

/**
 * A model setting as a dropdown. Its list opens right under the trigger, as
 * wide as it; to its right are the details of the model the pointer rests on
 * (or the one in use), and to theirs, when asked for, `extra`. The popup may
 * go past the screen's edge, but stays in the window: it moves left when the
 * window has no room on the right. On a narrow window the third pane goes
 * under the other two, and on a very narrow one all three stack; they
 * scroll together.
 *
 *   <ModelDropdown label="Speech" value={inUse} choices={…}
 *     trigger={name} details={(id, extra) => <ModelDetails …/>}
 *     onChoose={use} />
 */
export function ModelDropdown({
  label,
  value,
  choices,
  trigger,
  progress,
  details,
  extra,
  canChoose = () => true,
  onChoose,
  open,
  onOpenChange,
}: {
  /** What the dropdown chooses, for a screen reader and an agent. */
  label: string;
  /** The id of the choice in use; null when none is. */
  value: string | null;
  choices: ModelChoices;
  /** What the trigger shows. */
  trigger: ReactNode;
  /** How far a download is, 0 to 1, as a line under the trigger. */
  progress?: number | null;
  /** The details pane of the choice with `id`. */
  details: (id: string, extra: Extra) => ReactNode;
  /** The third pane for `id`, while `extra` is open; null when it has none. */
  extra?: (id: string) => ReactNode;
  /** False for a choice that cannot be made now: pressing it only shows its
      details. */
  canChoose?: (id: string) => boolean;
  onChoose: (id: string) => void;
  /** Given to open the list from elsewhere on the page. */
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}) {
  // The choice the details are of: the one the arrow keys are on, or the
  // one the pointer rests on. A pointer that only crosses a model on its way
  // to the details does not change them, or Delete there would change under
  // it to another model's. `looked` is the choice the pointer is on, and
  // `rest` the timer that makes it the one looked at.
  const [lookedAt, setLookedAt] = useState<string | null>(null);
  const looked = useRef<string | null>(null);
  const rest = useRef<number | undefined>(undefined);
  const settle = (id: string | null) => {
    window.clearTimeout(rest.current);
    if (id !== null)
      rest.current = window.setTimeout(() => setLookedAt(id), REST);
  };
  useEffect(() => () => window.clearTimeout(rest.current), []);
  // The choice whose press was refused: the press asks to close the list
  // right after, and finds it here.
  const refused = useRef<{ id: string; event?: Event } | null>(null);
  const [extraOpen, setExtraOpen] = useState(false);
  const all = choices.flatMap((group) => group.items);
  const about =
    all.find((one) => one.id === lookedAt) ??
    all.find((one) => one.id === value) ??
    all[0];
  const more = about && extraOpen ? extra?.(about.id) : null;
  const control: Extra = {
    open: extraOpen,
    show: () => setExtraOpen(true),
    toggle: () => setExtraOpen(!extraOpen),
  };
  // The list takes Enter and Space for choosing the model it highlights:
  // the buttons in the panes beside it keep them for themselves.
  const ownKeys = (event: KeyboardEvent) => {
    if (event.key === "Enter" || event.key === " ") event.stopPropagation();
  };

  // Tab goes from the list to the buttons in the panes beside it, and
  // Shift+Tab back, pane by pane: without this the list closes on
  // Tab, and a keyboard never reaches Delete or Languages.
  const from = useRef<HTMLElement | null>(null);
  const tabKey = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key !== "Tab") return;
    // The details stay as they are once the focus goes to their buttons.
    settle(null);
    const buttons = [
      ...event.currentTarget.querySelectorAll<HTMLElement>(
        "[data-pane] button:not([disabled])",
      ),
    ];
    const at = buttons.indexOf(document.activeElement as HTMLElement);
    const to = event.shiftKey
      ? at === 0
        ? from.current
        : buttons[at - 1]
      : buttons[at + 1];
    if (!to) return;
    if (at < 0) from.current = document.activeElement as HTMLElement;
    event.preventDefault();
    event.stopPropagation();
    to.focus();
  };

  // A button that had the focus can go, as Delete does once its model is
  // deleted: the focus then returns to the list, so the keys still work.
  useEffect(() => {
    if (from.current?.isConnected && document.activeElement === document.body)
      from.current.focus();
  });

  return (
    <Select
      value={value}
      open={open}
      onOpenChange={(next, change) => {
        // A choice that cannot be made keeps the list open on its details.
        const pressed = refused.current;
        refused.current = null;
        if (
          !next &&
          change.reason === "item-press" &&
          pressed !== null &&
          pressed.event === change.event
        ) {
          settle(null);
          setLookedAt(pressed.id);
          return change.cancel();
        }
        settle(null);
        if (next) {
          from.current = null;
          setLookedAt(null);
          looked.current = null;
          setExtraOpen(false);
        }
        onOpenChange?.(next);
      }}
      onHighlight={(id, { event }) => {
        if (id === null) return;
        looked.current = id;
        const pointer =
          event?.type.startsWith("pointer") || event?.type.startsWith("mouse");
        if (pointer) return settle(id);
        settle(null);
        setLookedAt(id);
      }}
      onValueChange={(id, change) => {
        if (id === null || id === value) return;
        if (!canChoose(id)) {
          if (change.reason === "item-press")
            refused.current = { id, event: change.event };
          return change.cancel();
        }
        onChoose(id);
      }}
    >
      <SelectTrigger aria-label={label}>
        {trigger}
        {progress != null && (
          <i
            className="absolute bottom-0 left-0 h-0.5 bg-accent transition-[width] duration-150 ease-linear"
            style={{ width: percent(progress) }}
          />
        )}
      </SelectTrigger>
      <SelectContent
        onKeyDownCapture={tabKey}
        className="flex max-h-[min(440px,var(--available-height))] overflow-hidden p-0 max-sm:max-w-[calc(100vw-16px)] max-sm:overflow-y-auto max-sm:min-[441px]:flex-wrap max-[440px]:flex-col"
      >
        <div
          style={{ minWidth: LIST, maxWidth: 240 }}
          onPointerMove={(event) => {
            if (event.pointerType !== "touch") settle(looked.current);
          }}
          onPointerLeave={() => settle(null)}
          className="shrink-0 overflow-y-auto border-e border-border p-1 max-[440px]:!max-w-none max-[440px]:border-e-0"
        >
          {choices.map((group, index) => (
            <Fragment key={group.label ?? index}>
              {!group.label && index > 0 && <SelectSeparator />}
              <SelectGroup>
                {group.label && <SelectLabel>{group.label}</SelectLabel>}
                {group.items.map((choice) => (
                  <SelectItem
                    key={choice.id}
                    value={choice.id}
                    label={choice.name}
                    end={
                      <>
                        {choice.tag && <Tag tag={choice.tag} />}
                        <Mark mark={choice.mark ?? null} />
                      </>
                    }
                    className={choice.mark === "in-use" ? "font-medium" : ""}
                  >
                    {choice.name}
                  </SelectItem>
                ))}
              </SelectGroup>
            </Fragment>
          ))}
        </div>
        {about && (
          <div
            data-pane
            style={{ width: DETAILS }}
            onKeyDown={ownKeys}
            className="flex shrink-0 flex-col overflow-y-auto px-3.5 pt-2.5 pb-3 max-[440px]:!w-auto"
          >
            {details(about.id, control)}
          </div>
        )}
        {more && (
          <div
            data-pane
            style={{ width: EXTRA }}
            className="shrink-0 overflow-y-auto border-s border-border px-3 pt-3 pb-3 max-sm:!w-full max-sm:border-s-0 max-sm:border-t"
          >
            {more}
          </div>
        )}
      </SelectContent>
    </Select>
  );
}

function Tag({ tag }: { tag: ModelTag }) {
  return (
    <span
      className={`shrink-0 rounded-full px-1.5 text-eyebrow ${tag.warn ? "bg-warning/15 text-warning" : "bg-accent/15 text-accent"}`}
    >
      {tag.text}
    </span>
  );
}

/** The tag of a model that is new, or deprecated: one that `retires` on a
    day, as `YYYY-MM-DD`. */
export function modelTag(
  model: { new?: boolean; retires?: string | null },
  words: { new: string; deprecated: string },
): ModelTag | undefined {
  if (model.retires) return { text: words.deprecated, warn: true };
  if (model.new) return { text: words.new };
}

/** A day as `YYYY-MM-DD`, as `language` writes it: "1 Mar 2027". */
export const shownDay = (day: string, language: string) =>
  new Date(`${day}T00:00:00Z`).toLocaleDateString(language, {
    dateStyle: "medium",
    timeZone: "UTC",
  });

function Mark({ mark }: { mark: ModelMark }) {
  if (mark === null) return null;
  return (
    <span className="flex shrink-0 items-center text-[12.5px] text-text-muted tabular-nums">
      {typeof mark === "number" ? (
        percent(mark)
      ) : mark === "in-use" ? (
        <CheckmarkIcon className="text-text-primary" />
      ) : mark === "opens" ? (
        <ExternalLinkIcon size={13} />
      ) : (
        <DownloadIcon size={13} />
      )}
    </span>
  );
}

/** The details pane: the model's name, an action at its top right, a
    warning such as the day it retires, then what is known of it. */
export function ModelDetails({
  name,
  action,
  warning,
  children,
}: {
  name: string;
  action?: ReactNode;
  warning?: string;
  children?: ReactNode;
}) {
  return (
    <>
      <div className="mb-1 flex min-h-[30px] items-center gap-2">
        <h4 className="m-0 me-auto min-w-0 truncate text-caption font-semibold text-text-primary">
          {name}
        </h4>
        {action}
      </div>
      {warning && (
        <p className="m-0 mb-1.5 text-eyebrow font-normal text-warning">
          {warning}
        </p>
      )}
      {children}
    </>
  );
}

/** The details' action: deleting a downloaded model, or stopping its
    download. */
export function ModelAction({
  kind,
  label,
  onClick,
}: {
  kind: "delete" | "cancel";
  /** Its name, for a screen reader and as a tooltip. */
  label: string;
  onClick: () => void;
}) {
  return (
    <Button
      variant="ghost"
      size="none"
      aria-label={label}
      title={label}
      onClick={onClick}
      className="-me-1.5 h-7 w-7"
    >
      {kind === "delete" ? <TrashIcon size={15} /> : <XmarkIcon size={14} />}
    </Button>
  );
}

export type MeterValue = number | boolean | string;
export type Meter = { label: string; value: MeterValue };

/**
 * A model's strengths: a number is dots out of five, a text is shown as it
 * is, and true or false is a yes or a no. With `opens`, the meter of that
 * label opens the dropdown's third pane, on hover and on a click; Enter
 * or Space opens and closes it.
 */
export function ModelMeters({
  meters,
  text = (words) => words,
  yes,
  no,
  opens,
}: {
  meters: Meter[];
  /** The words of a label or a text value as shown, such as translated. */
  text?: (words: string) => string;
  yes: string;
  no: string;
  opens?: Extra & { label: string };
}) {
  return (
    <div className="flex flex-col text-[13px]">
      {meters.map(({ label, value }) => {
        const shown = (
          <>
            <span className="text-text-muted">{text(label)}</span>
            <span className="flex items-center gap-1 text-text-secondary tabular-nums">
              <MeterShown value={value} text={text} yes={yes} no={no} />
              {opens?.label === label && (
                <ChevronRightIcon size={12} className="text-text-muted" />
              )}
            </span>
          </>
        );
        const row =
          "-mx-1.5 flex min-h-7 items-center justify-between gap-2.5 rounded-sm px-1.5";
        return opens?.label === label ? (
          <Button
            key={label}
            variant="ghost"
            size="none"
            aria-expanded={opens.open}
            onPointerEnter={opens.show}
            // The pointer opened it on its way: a click keeps it open, and
            // only a key press (no click count) closes it again.
            onClick={(event) =>
              event.detail === 0 ? opens.toggle() : opens.show()
            }
            className={`${row} font-normal ${opens.open ? "bg-surface-hover" : ""}`}
          >
            {shown}
          </Button>
        ) : (
          <div key={label} className={row}>
            {shown}
          </div>
        );
      })}
    </div>
  );
}

function MeterShown({
  value,
  text,
  yes,
  no,
}: {
  value: MeterValue;
  text: (words: string) => string;
  yes: string;
  no: string;
}) {
  if (typeof value === "number")
    return (
      <span role="img" aria-label={`${value}/5`} className="flex gap-[3px]">
        {[1, 2, 3, 4, 5].map((dot) => (
          <i
            key={dot}
            className={`h-1.5 w-1.5 rounded-full ${dot <= value ? "bg-text-primary" : "bg-border-strong"}`}
          />
        ))}
      </span>
    );
  if (value === true)
    return (
      <>
        <CheckmarkIcon size={13} />
        {yes}
      </>
    );
  if (value === false) return <span aria-label={no}>—</span>;
  return <>{text(value)}</>;
}

/** The third pane for a speech model: the languages it knows, by name, in
    two columns. */
export function LanguageList({
  heading,
  names,
}: {
  /** Such as "30 languages". */
  heading: string;
  names: string[];
}) {
  const sorted = [...names].sort((a, b) => a.localeCompare(b));
  return (
    <>
      <h5 className="m-0 mb-2 text-eyebrow text-text-muted">{heading}</h5>
      <ul className="m-0 grid list-none grid-cols-2 gap-x-3 gap-y-0.5 p-0 text-[13px] leading-5 text-text-secondary">
        {sorted.map((name) => (
          <li key={name} className="truncate" title={name}>
            {name}
          </li>
        ))}
      </ul>
    </>
  );
}
