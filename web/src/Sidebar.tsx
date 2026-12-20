import { useEffect, useRef, useState } from "react";
import {
  Command,
  CommandEmpty,
  CommandInput,
  CommandItem,
  CommandList,
} from "@ui-sdk/react/command";
import { appGroups } from "./Apps";
import { NavItem } from "@/components/ui/NavItem";
import { brand } from "@/components/shared/CloudControls";
import type { App, Status } from "./server";
import { fieldChrome } from "@/components/shared/dialogChrome";
import {
  SlidersIcon,
  SparklesIcon,
  type IconComponent,
  MagnifyingGlassIcon,
  XmarkIcon,
} from "@/components/icons/sf";

type Section = {
  id: string;
  label: string;
  icon: IconComponent;
  app?: App;
};

export function categories(status: Status): Section[] {
  return [
    ...status.apps.map((app) => ({
      id: `app:${app.id}`,
      label: app.name,
      icon: app.id === "talkmate" ? TalkMateMark : AppIcon,
      app,
    })),
    { id: "devices", label: "Devices", icon: DevicesIcon },
    { id: "models", label: "AI Models", icon: SparklesIcon },
    { id: "advanced", label: "Advanced", icon: SlidersIcon },
  ];
}

const TalkMateMark = () => (
  <svg
    width="20"
    height="20"
    viewBox="0 0 64 64"
    aria-hidden="true"
    fill="currentColor"
  >
    {[18, 36, 58, 36, 18].map((height, i) => (
      <rect
        key={i}
        x={4.5 + i * 12}
        y={(64 - height) / 2}
        width="7"
        height={height}
        rx="3.5"
      />
    ))}
  </svg>
);

const AppIcon = () => (
  <svg
    width="20"
    height="20"
    viewBox="0 0 20 20"
    aria-hidden="true"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.4"
  >
    <rect x="2.5" y="3" width="15" height="14" rx="3" />
    <path d="M3 7h14" />
  </svg>
);

const DevicesIcon = () => (
  <svg
    width="20"
    height="20"
    viewBox="0 0 20 20"
    aria-hidden="true"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.4"
    strokeLinecap="round"
  >
    <path d="M15 7V5q0-2-2-2H4Q2 3 2 5v6q0 2 2 2h6m-2 0v3m-2 0h4" />
    <rect x="13" y="10" width="5" height="8" rx="1.5" />
  </svg>
);

function settings(section: Section, status: Status) {
  if (section.app) {
    return appGroups(section.app, status).flatMap(({ title, rows }) =>
      rows.flatMap(({ label, kind }) => {
        const items = [{ label, keywords: title ?? "" }];
        if (kind === "automatic" && status.automatic_styling)
          items.push({
            label: "Apps and websites",
            keywords: "automatic styling customize",
          });
        return items;
      }),
    );
  }
  switch (section.id) {
    case "devices":
      return [
        {
          label: `${status.devices.length} ${status.devices.length === 1 ? "device" : "devices"}`,
          keywords: "connected devices add pair phone computer",
        },
        ...status.devices.map((device) => ({
          label: device.name,
          keywords: "disconnect",
        })),
      ];
    case "models":
      return [
        {
          label: "Downloaded models",
          keywords: "on this computer local manage library",
        },
        {
          label: "Custom models",
          keywords: "add a model import GGUF Hugging Face local file speech cleanup",
        },
        ...Array.from(
          new Set(
            status.text
              .filter((p) => p.kind === "chat")
              .map((p) => (brand(p.id) === p.id ? p.name : brand(p.id))),
          ),
        ).map((label) => ({
          label,
          keywords: "AI plans API key sign in install update",
        })),
      ];
    default:
      return [
        "Server Key",
        "Address for other devices",
        "Address for AI agents",
      ].map((label) => ({ label, keywords: "connection copy" }));
  }
}

const normalize = (text: string) =>
  text
    .normalize("NFD")
    .replace(/\p{M}/gu, "")
    .toLowerCase()
    .replace(/\s+/g, " ")
    .trim();

function searchSettings(query: string, sections: Section[], status: Status) {
  const term = normalize(query);
  if (!term) return [];
  const words = term.split(" ");
  return sections
    .flatMap((section) =>
      settings(section, status).flatMap(({ label, keywords }, index) => {
        const fields = normalize(`${label} ${section.label} ${keywords}`);
        if (!words.every((word) => fields.includes(word))) return [];
        const text = normalize(label);
        const rank = text.startsWith(term) ? 2 : text.includes(term) ? 1 : 0;
        return [{ section, label, id: `${section.id}:${index}`, rank }];
      }),
    )
    .sort((a, b) => b.rank - a.rank);
}

/** True while an input method (Japanese, Chinese, Korean…) is composing.
    WebKit sends the Enter that confirms a composition with keyCode 229. */
const isComposing = (event: KeyboardEvent) =>
  event.isComposing || event.keyCode === 229;

export function Sidebar({
  sections,
  status,
  active,
  onPick,
}: {
  status: Status;
  sections: Section[];
  active: Section;
  onPick: (section: Section, row?: string) => void;
}) {
  const [query, setQuery] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);
  const searching = query.trim().length > 0;
  const results = searchSettings(query, sections, status);
  const nav = (section: Section) => (
    <NavItem
      key={section.id}
      icon={section.icon}
      label={section.label}
      isActive={section.id === active.id}
      onClick={() => onPick(section)}
    />
  );
  useEffect(() => {
    const focusSearch = (event: KeyboardEvent) => {
      if (event.defaultPrevented || isComposing(event)) return;
      const plain = !event.metaKey && !event.ctrlKey && !event.altKey;
      const slash = event.key === "/" && plain;
      // `code` too: on a Cyrillic layout the F key types another letter.
      const find =
        (event.key.toLowerCase() === "f" || event.code === "KeyF") &&
        (event.metaKey || event.ctrlKey) &&
        !event.altKey &&
        !event.shiftKey;
      if (!slash && !find) return;
      // "/" is a character to type in any other field.
      const target = event.target;
      if (
        slash &&
        target instanceof HTMLElement &&
        (target.matches("input, textarea") || target.isContentEditable)
      )
        return;
      // A dialog opened from Settings owns the keyboard.
      if (
        document.querySelector(
          "[role=dialog], [role=menu], [role=listbox]:not([hidden]):not(.hidden)",
        )
      )
        return;
      event.preventDefault();
      inputRef.current?.focus();
      inputRef.current?.select();
    };
    window.addEventListener("keydown", focusSearch);
    return () => window.removeEventListener("keydown", focusSearch);
  }, []);

  return (
    <aside className="flex w-[220px] shrink-0 flex-col gap-1 overflow-y-auto border-e border-border bg-canvas px-3 pt-6 pb-4 max-sm:max-h-[45dvh] max-sm:w-full max-sm:border-e-0 max-sm:border-b max-sm:py-3">
      <h1 className="px-2.5 pb-3 text-heading-3 max-sm:hidden">Settings</h1>
      <Command
        query={query}
        onQueryChange={(next) => setQuery(next.trim() ? next : "")}
        // `searchSettings` already chose the rows and their order.
        filter={false}
        onAction={(id) => {
          const item = results.find((result) => result.id === id);
          if (!item) return;
          setQuery("");
          onPick(item.section, item.label);
        }}
        className="contents"
      >
        <label
          className={`mb-3 max-sm:mb-0 flex h-8 shrink-0 items-center gap-2 ps-2.5 pe-1.5 text-text-muted ${fieldChrome}`}
        >
          <MagnifyingGlassIcon size={14} />
          <CommandInput
            ref={inputRef}
            // The SDK's list is always open. Ours shows only with results.
            render={<input aria-expanded={results.length > 0} />}
            aria-label="Search settings"
            placeholder="Search"
            spellCheck={false}
            autoComplete="off"
            className="min-w-0 flex-1 bg-transparent text-caption text-text-primary outline-none placeholder:text-text-muted"
          />
          {searching && (
            <button
              type="button"
              onClick={() => {
                setQuery("");
                inputRef.current?.focus();
              }}
              aria-label="Clear search"
              className="flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-md hover:bg-overlay-hover hover:text-text-secondary"
            >
              <XmarkIcon className="scale-[0.8]" />
            </button>
          )}
        </label>
        <CommandEmpty
          className={
            searching && results.length === 0
              ? "px-3 py-6 text-center text-small text-text-muted"
              : "sr-only"
          }
        >
          {searching ? "No settings found" : ""}
        </CommandEmpty>
        {!searching && (
          <nav
            aria-label="Settings categories"
            onKeyDown={(event) => {
              const buttons = Array.from(
                event.currentTarget.querySelectorAll("button"),
              );
              const current = buttons.indexOf(
                event.target as HTMLButtonElement,
              );
              if (current < 0) return;
              const step = ["ArrowDown", "ArrowRight"].includes(event.key)
                ? 1
                : ["ArrowUp", "ArrowLeft"].includes(event.key)
                  ? -1
                  : 0;
              if (!step) return;
              event.preventDefault();
              buttons[
                (current + step + buttons.length) % buttons.length
              ].focus();
            }}
            className="flex flex-1 flex-col gap-1 max-sm:flex-row max-sm:overflow-x-auto max-sm:py-1 max-sm:[&_button]:w-auto"
          >
            {sections.slice(0, -2).map(nav)}
            <div className="mt-auto flex flex-col gap-1 border-t border-border pt-3 max-sm:contents">
              {sections.slice(-2).map(nav)}
            </div>
          </nav>
        )}
        <CommandList
          aria-label="Search settings"
          className={
            results.length > 0
              ? "-mx-1 flex min-h-0 flex-col gap-0.5 overflow-y-auto px-1"
              : "hidden"
          }
        >
          {results.map((item) => {
            const Icon = item.section.icon;
            return (
              <CommandItem
                key={item.id}
                value={item.id}
                className="flex w-full cursor-pointer items-center gap-2.5 rounded-sm py-1.5 ps-2.5 pe-3 text-start transition-colors data-highlighted:bg-nav-selection"
              >
                <span className="flex w-5 shrink-0 justify-center text-text-muted">
                  <Icon />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-caption font-medium text-text-primary">
                    {item.label}
                  </span>
                  <span className="block truncate text-small text-text-muted">
                    {item.section.label}
                  </span>
                </span>
              </CommandItem>
            );
          })}
        </CommandList>
      </Command>
    </aside>
  );
}

/** How long a reveal waits for its row to render, such as a model row that
    loads its models first. */
const REVEAL_WAIT_MS = 1500;

/** Stops the reveal still waiting for its row, if any. */
let cancelPendingReveal: (() => void) | undefined;

/**
 * Scrolls the Settings row titled `label` into view and flashes it so the
 * eye finds it. Rows mark themselves with
 * `data-setting-row` (see SettingContainer). Call it as the row's category
 * opens: it waits a moment for the row to render.
 */
export function revealSettingRow(container: HTMLElement | null, label: string) {
  cancelPendingReveal?.();
  if (!container) return;
  const find = () =>
    Array.from(
      container.querySelectorAll<HTMLElement>("[data-setting-row]"),
    ).find((element) => element.querySelector("h4")?.textContent === label);

  const row = find();
  if (row) return flashRow(row);
  const observer = new MutationObserver(() => {
    const row = find();
    if (!row) return;
    stop();
    flashRow(row);
  });
  const timer = window.setTimeout(() => stop(), REVEAL_WAIT_MS);
  const stop = () => {
    observer.disconnect();
    window.clearTimeout(timer);
    cancelPendingReveal = undefined;
  };
  observer.observe(container, { childList: true, subtree: true });
  cancelPendingReveal = stop;
}

function flashRow(row: HTMLElement) {
  const reduceMotion = window.matchMedia(
    "(prefers-reduced-motion: reduce)",
  ).matches;
  row.scrollIntoView({
    block: "center",
    behavior: reduceMotion ? "auto" : "smooth",
  });
  row.classList.remove("setting-row-flash");
  void row.offsetWidth; // Restarts the flash when the same row is picked again.
  row.classList.add("setting-row-flash");
  row.addEventListener(
    "animationend",
    () => row.classList.remove("setting-row-flash"),
    { once: true },
  );
}
