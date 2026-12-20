import { useState } from "react";
import { Radio, RadioGroup } from "@ui-sdk/react/radio";
import { CheckmarkIcon } from "@/components/icons/sf";
import { Button } from "@/components/shadcn/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectSeparator,
  SelectTrigger,
} from "@/components/shadcn/select";
import { ToggleGroup, ToggleGroupItem } from "@/components/shadcn/toggle-group";
import { Group, Row, Setting } from "@/components/shared/SettingsRows";
import { Switch } from "@/components/ui/ToggleSwitch";
import { Window } from "./parts";
import {
  CATEGORIES,
  categoryName,
  categoryStyle,
  change,
  pickCategoryStyle,
  STYLES,
  type Category,
  type Place,
  type Status,
  type Style,
} from "./server";

/** What each style does, in a few words. */
const TRAITS: Record<Style, string> = {
  semi_casual: "Less caps + Less punctuation",
  semi_formal: "Caps + Punctuation",
  formal: "Caps + Punctuation + Full words",
};

// What S1-mini made of one dictation per category in each style. `{…}`
// marks what differs: very casual against Casual, and Casual and Formal.
// against the style to their left.
const SAMPLES: Record<Category, Record<Style, string>> = {
  email: {
    semi_casual:
      "{h}i {s}am,\n\n{t}hanks for the draft{,} I'll reply by Friday\n\n{b}est,\nMaya",
    semi_formal:
      "{H}i {S}am,\n\n{T}hanks for the draft{.} I'll reply by Friday{.}\n\n{B}est,\nMaya",
    formal:
      "Hi Sam,\n\nThanks for the draft. {I will} reply by Friday.\n\nBest,\nMaya",
  },
  work_chat: {
    semi_casual:
      "{um c}an we move the meeting to Thursday? {i}t's {gonna} work better",
    semi_formal:
      "{C}an we move the meeting to Thursday? {I}t's {going to} work better{.}",
    formal:
      "Can we move the meeting to Thursday? It {is} going to work better.",
  },
  personal_chat: {
    semi_casual: "{h}ey, I'm running late. {t}here's so much traffic",
    semi_formal: "{H}ey, I'm running late. {T}here's so much traffic{.}",
    formal: "Hey, {I am} running late. There {is} so much traffic.",
  },
  everything_else: {
    semi_casual: "{h}mm, I'm {gonna} be late. {t}here's a cute dog outside",
    semi_formal:
      "{H}mm, I'm {going to} be late. {T}here's a cute dog outside{.}",
    formal: "Hmm, {I am} going to be late. There {is} a cute dog outside.",
  },
};

/** A sample, with its `{…}` parts in semibold green: the one place colour
    shows a difference rather than a status. */
function Marked({ text }: { text: string }) {
  return text.split(/(\{[^}]*\})/).map((part, index) =>
    part.startsWith("{") ? (
      <mark key={index} className="bg-transparent font-semibold text-success">
        {part.slice(1, -1)}
      </mark>
    ) : (
      part
    ),
  );
}

/**
 * Automatic styling, in the dictation settings: the switch, the style of
 * each category, and the apps and websites. Everything else's style is the
 * writing style.
 */
export function AutomaticStyling({ status }: { status: Status }) {
  const [category, setCategory] = useState<Category>("email");
  const [customizing, setCustomizing] = useState(false);
  const on = status.automatic_styling;
  return (
    <>
      <Setting
        row={
          <Row title="Automatic styling">
            <Switch
              checked={on}
              aria-label="Automatic styling"
              onChange={(next) => change({ automatic_styling: next })}
            />
          </Row>
        }
      >
        {on && (
          <div className="@container flex flex-col gap-3 pt-1">
            <ToggleGroup
              aria-label="Where you dictate"
              value={[category]}
              deselectable={false}
              width="fill"
              className="w-full @max-[440px]:grid @max-[440px]:grid-cols-2"
              onValueChange={(next) => {
                const picked = next[0] as Category | undefined;
                if (picked) setCategory(picked);
              }}
            >
              {CATEGORIES.map(([value, label]) => (
                <ToggleGroupItem key={value} value={value}>
                  {label}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
            <StyleCards status={status} category={category} />
          </div>
        )}
      </Setting>
      {on && (
        <Row title="Apps and websites">
          <Button size="row" onClick={() => setCustomizing(true)}>
            Customize
          </Button>
        </Row>
      )}
      {customizing && (
        <PlacesWindow status={status} onClose={() => setCustomizing(false)} />
      )}
    </>
  );
}

/** The styles of one category, side by side, each with its sample. The
    cards share their rows (subgrid), so names, traits and samples line
    up. */
function StyleCards({
  status,
  category,
}: {
  status: Status;
  category: Category;
}) {
  const style = categoryStyle(status, category);
  return (
    <RadioGroup
      aria-label={`${categoryName(category)} style`}
      value={style}
      onValueChange={(value) => {
        if (value && value !== style)
          void pickCategoryStyle(category, value as Style);
      }}
      className="grid grid-cols-1 gap-2 @min-[440px]:grid-cols-3"
    >
      {STYLES.map(([value, label]) => (
        <Radio
          key={value}
          value={value}
          className="group row-span-3 grid cursor-pointer grid-rows-subgrid gap-y-0 rounded-lg border border-border bg-surface px-3 pt-2.5 pb-3 text-start transition-colors outline-none hover:border-border-strong focus-visible:border-accent data-checked:border-[1.5px] data-checked:border-accent"
        >
          <span className="flex items-center gap-2">
            <span className="text-caption font-medium text-text-primary">
              {label}
            </span>
            <CheckmarkIcon
              size={14}
              className="ms-auto hidden text-accent group-data-checked:block"
            />
          </span>
          <span className="mt-0.5 text-[13px] leading-[18px] text-text-muted">
            {TRAITS[value]}
          </span>
          <span className="mt-2.5 border-t border-border pt-2.5 text-[13px] leading-5 whitespace-pre-line text-text-secondary">
            <Marked text={SAMPLES[category][value]} />
          </span>
        </Radio>
      ))}
    </RadioGroup>
  );
}

/** The Select's value that leaves a place to the server's guess. */
const AUTOMATIC = "automatic";

/** What a place counts as: the server's guess, quiet as a placeholder, or
    the owner's choice. */
function PlaceCategory({ place }: { place: Place }) {
  const value = place.chosen ?? AUTOMATIC;
  const guess = categoryName(place.guess);
  return (
    <Select
      value={value}
      onValueChange={(next) => {
        if (next === null || next === value) return;
        void change({
          place: { id: place.id, category: next === AUTOMATIC ? null : next },
        });
      }}
    >
      <SelectTrigger aria-label={`${place.name} counts as`}>
        {place.chosen ? (
          categoryName(place.chosen)
        ) : (
          <span className="font-normal text-text-muted">{guess}</span>
        )}
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={AUTOMATIC} label="Automatic">
          Automatic
          <span className="ms-1.5 font-normal text-text-muted">{guess}</span>
        </SelectItem>
        <SelectSeparator />
        {CATEGORIES.map(([id, label]) => (
          <SelectItem key={id} value={id} label={label}>
            {label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/** Every app and website dictated in, and what each counts as. */
function PlacesWindow({
  status,
  onClose,
}: {
  status: Status;
  onClose: () => void;
}) {
  const sorted = [...status.places].sort((one, other) =>
    one.name.localeCompare(other.name),
  );
  const list = (title: string, places: Place[]) =>
    places.length > 0 && (
      <Group title={title}>
        {places.map((place) => (
          <Row key={place.id} title={place.name}>
            <PlaceCategory place={place} />
          </Row>
        ))}
      </Group>
    );
  return (
    <Window title="Apps and websites" width={480} onClose={onClose}>
      {sorted.length === 0 ? (
        <p className="m-0 rounded-lg border border-border px-4 py-6 text-center text-caption text-text-muted">
          Dictate in an app or website to customize its style here.
        </p>
      ) : (
        <div className="min-h-0 space-y-5 overflow-y-auto">
          <p className="m-0 -mb-2 text-caption text-text-muted">
            The server guesses what each one is, shown in grey. Pick one to
            change it. A website’s choice comes before its browser’s.
          </p>
          {list(
            "Apps",
            sorted.filter((place) => place.id.startsWith("app:")),
          )}
          {list(
            "Websites",
            sorted.filter((place) => place.id.startsWith("site:")),
          )}
        </div>
      )}
    </Window>
  );
}
