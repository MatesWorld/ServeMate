import { useState } from "react";
import {
  CheckmarkIcon,
  ChevronUpDownIcon,
  MagnifyingGlassIcon,
} from "../icons/sf";
import { Popover, PopoverContent, PopoverTrigger } from "../shadcn/popover";
import { selectTriggerClass } from "../shadcn/select";
import { Switch } from "../ui/ToggleSwitch";
import { fieldChrome } from "./dialogChrome";

// The Dictation languages picker of ServeMate's page; the app uses only
// `languageNames`. It keeps nothing: what is picked, and every word on it,
// is passed in.

/** Case- and accent-insensitive, so "francais" finds "Français". */
const fold = (text: string) =>
  text
    .normalize("NFD")
    .replace(/\p{Diacritic}/gu, "")
    .toLocaleLowerCase();

/** Language names in `locale`, in their own language, and as a list; and
    the order and search every list of languages shares. */
export function languageNames(locale: string) {
  // One formatter per locale: sorting and search name every language.
  const formatters = new Map<string, Intl.DisplayNames>();
  const named = (inLocale: string, code: string) => {
    let formatter = formatters.get(inLocale);
    if (!formatter) {
      formatter = new Intl.DisplayNames([inLocale], { type: "language" });
      formatters.set(inLocale, formatter);
    }
    const label = formatter.of(code) ?? code;
    return label.charAt(0).toLocaleUpperCase(inLocale) + label.slice(1);
  };
  const name = (code: string) => named(locale, code);
  const list = new Intl.ListFormat([locale], { type: "conjunction" });
  return {
    name,
    nativeName: (code: string) => named(code, code),
    list: (codes: string[]) => list.format(codes.map(name)),
    /** English first, then by name in `locale`. */
    sorted: <C extends string>(codes: C[]) =>
      [...codes].sort((a, b) =>
        a === "en"
          ? -1
          : b === "en"
            ? 1
            : name(a).localeCompare(name(b), locale),
      ),
    /** The languages a query names, in `locale`, their own or English. */
    search: <C extends string>(codes: C[], query: string) => {
      const needle = fold(query.trim());
      return needle
        ? codes.filter((code) =>
            [name(code), named(code, code), named("en", code)]
              .map(fold)
              .some((label) => label.includes(needle)),
          )
        : codes;
    },
  };
}
export type LanguageNames = ReturnType<typeof languageNames>;

/** The picker's words. */
export type LanguagesText = {
  /** What it picks, such as "Dictation languages". */
  label: string;
  autoDetect: string;
  /** The search field's placeholder, such as "Search 25 languages". */
  search: string;
  noneFound: string;
};

type PickerProps<C extends string> = {
  /** The languages the speech model in use knows. */
  offered: C[];
  /** The ones ticked, in the order picked: at least one. */
  picks: C[];
  /** Whether the model finds the language itself; the list is then off. */
  auto: boolean;
  onToggle: (code: C) => void;
  onAuto: (on: boolean) => void;
  names: LanguageNames;
  text: LanguagesText;
};

/** The Dictation languages dropdown: the picks, or Auto-detect, on a
    trigger like a dropdown's, the width of every row's control, and the
    picker under it. */
export function LanguagesDropdown<C extends string>(props: PickerProps<C>) {
  const { picks, auto, names, text } = props;
  const summary = auto
    ? text.autoDetect
    : `${names.name(picks[0])}${picks.length > 1 ? ` +${picks.length - 1}` : ""}`;
  return (
    <Popover>
      <PopoverTrigger
        aria-label={`${text.label}: ${auto ? summary : names.list(picks)}`}
        className={selectTriggerClass}
      >
        <span className="min-w-0 flex-1 truncate">{summary}</span>
        <ChevronUpDownIcon size={12} className="text-text-muted" />
      </PopoverTrigger>
      <PopoverContent
        aria-label={text.label}
        initialFocus="[data-language-search]"
        className="w-[280px] overflow-visible p-1.5"
      >
        <LanguagesPicker {...props} />
      </PopoverContent>
    </Popover>
  );
}

/**
 * The picker (a popover opens, closes and places it): Auto-detect, a search,
 * and the model's languages to tick, the picked ones first. The order holds
 * while it is open, so ticking a box never moves the list under the pointer.
 * The last pick can't be unticked: turn on Auto-detect instead.
 */
export function LanguagesPicker<C extends string>({
  offered,
  picks,
  auto,
  onToggle,
  onAuto,
  names,
  text,
}: PickerProps<C>) {
  const [query, setQuery] = useState("");
  const [order] = useState(() => {
    const rest = names.sorted(offered).filter((code) => !picks.includes(code));
    return { codes: [...picks, ...rest], picked: picks.length };
  });
  const shown = names.search(order.codes, query);
  const option = (code: C) => {
    const checked = picks.includes(code);
    const last = checked && picks.length === 1;
    const name = names.name(code);
    const native = names.nativeName(code);
    return (
      <button
        key={code}
        type="button"
        role="checkbox"
        aria-checked={checked}
        aria-disabled={auto || last}
        tabIndex={auto ? -1 : 0}
        onClick={() => {
          if (!auto && !last) onToggle(code);
        }}
        className="flex min-h-9 w-full cursor-pointer items-center gap-2.5 rounded-sm px-2 text-start outline-none hover:bg-surface-hover focus-visible:bg-surface-hover aria-disabled:cursor-default"
      >
        <span className="min-w-0 flex-1 truncate text-caption text-text-primary">
          {name}
        </span>
        {native !== name && (
          <span
            lang={code}
            dir="auto"
            className="shrink-0 text-[12.5px] text-text-muted"
          >
            {native}
          </span>
        )}
        <span
          className={`flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-xs ${
            checked
              ? "bg-accent text-action-text"
              : "border border-border-strong"
          }`}
          aria-hidden
        >
          {checked && <CheckmarkIcon size={12} filled />}
        </span>
      </button>
    );
  };
  const first = shown.filter(
    (code) => order.codes.indexOf(code) < order.picked,
  );
  const rest = shown.filter(
    (code) => order.codes.indexOf(code) >= order.picked,
  );

  return (
    <div
      className="flex flex-col gap-1.5"
      // The arrow keys step through the search field and the languages.
      onKeyDown={(event) => {
        const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
        if (step === undefined) return;
        const items = Array.from(
          event.currentTarget.querySelectorAll<HTMLElement>(
            "input, [role=checkbox]:not([tabindex='-1'])",
          ),
        );
        const index = items.indexOf(document.activeElement as HTMLElement);
        if (index < 0) return;
        event.preventDefault();
        items[Math.max(0, Math.min(items.length - 1, index + step))]?.focus();
      }}
    >
      <div className="flex min-h-10 items-center justify-between gap-3 ps-2 pe-1.5">
        <span
          id="dictation-auto-detect"
          className="text-caption font-medium text-text-primary"
        >
          {text.autoDetect}
        </span>
        <Switch
          checked={auto}
          onChange={onAuto}
          aria-labelledby="dictation-auto-detect"
        />
      </div>
      <label
        className={`mx-0.5 flex h-8 shrink-0 items-center gap-2 px-2.5 text-text-muted ${fieldChrome}`}
      >
        <MagnifyingGlassIcon size={14} />
        <input
          data-language-search
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder={text.search}
          aria-label={text.search}
          autoComplete="off"
          className="min-w-0 flex-1 bg-transparent text-[13px] text-text-primary outline-none placeholder:text-text-muted"
        />
      </label>
      <div
        role="group"
        aria-label={text.label}
        className={`flex max-h-[228px] flex-col overflow-y-auto transition-opacity ${
          auto ? "opacity-40" : ""
        }`}
      >
        {shown.length === 0 ? (
          <p className="px-2 py-1.5 text-[13px] text-text-muted">
            {text.noneFound}
          </p>
        ) : (
          <>
            {first.map(option)}
            {first.length > 0 && rest.length > 0 && (
              <div className="mx-2 my-1 h-px shrink-0 bg-border" />
            )}
            {rest.map(option)}
          </>
        )}
      </div>
    </div>
  );
}
