// What the page knows of the server, and how it asks the server to change.
//
// The page opens only on the server's own computer, which needs no key. It
// shows the server's status as the server sends it (`/v1/events`), and keeps
// nothing of its own but what is open on the screen.

import { useMemo, useSyncExternalStore } from "react";
import { toast } from "@ui-sdk/react/toast";
import {
  deleteKey,
  deleteWithUndo,
  isBeingDeleted,
  keepItem,
  useHiddenDeletes,
} from "@/lib/undoDelete";
import type { Meter } from "@/components/shared/ModelDropdown";

/** A model that runs on this computer, with its card. */
export type Model = {
  id: string;
  name: string;
  kind: "speech" | "text";
  meters: Meter[];
  /** Speech: the languages it knows, as ISO codes. */
  languages: string[];
  writing_style: boolean;
  installed: boolean;
  /** How far a running download is, 0 to 1. */
  downloading?: number;
  preparing: boolean;
  /** The day a deprecated model retires, as `YYYY-MM-DD`. */
  retires?: string;
  /** Whether the model was added to the list lately. */
  new: boolean;
};

export type ProviderModel = {
  efforts?: string[];
  id: string;
  name: string;
  /** Whether its provider offers Fast for it. */
  fast?: boolean;
};

/** How hard a plan's model thinks before it answers. */
export const EFFORTS = [
  ["off", "Off"],
  ["minimal", "Minimal"],
  ["low", "Low"],
  ["medium", "Medium"],
  ["high", "High"],
  ["xhigh", "Extra high"],
  ["max", "Max"],
  ["ultra", "Ultra"],
  ["persistent", "Persistent"],
] as const;
export type Effort = (typeof EFFORTS)[number][0];

/** A way to run a text model: an AI plan of the owner, or this computer. */
export type Provider = {
  dictation_model?: string;
  id: string;
  name: string;
  kind: "chat" | "completion";
  ready: boolean;
  problem?: string;
  action?: "use" | "sign_in" | "install" | "check_again";
  link?: string;
  account?: string;
  models: ProviderModel[];
  default_model?: string;
  /** Whether it is set to answer in Fast. */
  fast?: boolean;
  /** Whether the signed-in account may use Fast now. */
  fast_allowed?: boolean;
  /** Whether the provider refused Fast when it was last asked for. */
  fast_refused?: boolean;
  /** How hard its model is set to think; absent where there is no choice. */
  effort?: Effort;
  /** The installed CLI version, when the provider runs a local CLI program. */
  version?: string;
  /** The newest usable CLI version. Equal to version when current. */
  latest_version?: string;
  /** Its program's install or update state, when the server can install or
      update it. */
  install?: {
    /** The official command, to run in a terminal instead. */
    command: string;
    installing?: boolean;
    failed?: boolean;
  };
};

export type Device = {
  id: string;
  name: string;
  kind: "phone" | "computer";
  system?: string;
  /** When it last used the server, in seconds since 1970. */
  active: number;
};

/** The writing styles, from the least formal. An old saved `casual` reads
    as the first. */
export const STYLES = [
  ["semi_casual", "very casual"],
  ["semi_formal", "Casual"],
  ["formal", "Formal."],
] as const;
export type Style = (typeof STYLES)[number][0];

/** Where a person dictates, for Automatic styling. */
export const CATEGORIES = [
  ["email", "Email"],
  ["work_chat", "Work chat"],
  ["personal_chat", "Personal chat"],
  ["everything_else", "Everything else"],
] as const;
export type Category = (typeof CATEGORIES)[number][0];

/** One control of an app's section, as the app declared it (see
    `docs/apps.md`). Bound controls show settings the server keeps for every
    app; the others keep a value of the app's own, by `key`. */
export type Control =
  | { kind: "speech" | "cleanup" | "dictation"; label: string }
  | { kind: "toggle"; key: string; label: string; default: boolean }
  | {
      kind: "text";
      key: string;
      label: string;
      default: string;
      placeholder?: string;
      max_length?: number;
    }
  | {
      kind: "select";
      key: string;
      label: string;
      options: { value: string; label: string }[];
      default?: string;
    }
  | { kind: "model"; key: string; label: string; models: Model["kind"] };

/** An app that uses the server, with its section and its own values. */
export type App = {
  id: string;
  name: string;
  controls: Control[];
  values: Record<string, unknown>;
};

/** An app or website a device dictated in. */
export type Place = {
  /** `app:` and the app, or `site:` and the website's host name. */
  id: string;
  name: string;
  /** What the server guesses it is. */
  guess: Category;
  /** What the owner chose it is, over the guess. */
  chosen?: Category;
};

/** What a chat model is told: once for every style, and once per style. */
export type Instructions<Text = string | null> = { base: Text } & Record<
  Style,
  Text
>;

export type Status = {
  cloud: {
    speech?: string | null;
    smart: boolean;
    delay: string;
    openai_batch: boolean;
    openai_realtime?: boolean;
    gemini_batch: boolean;
  };
  computer: string;
  system: string;
  models: Model[];
  /** The card of the chat providers in `text`. */
  plan: { name: string; meters: Meter[] };
  text: Provider[];
  speech: string | null;
  cleanup: {
    provider: string;
    model: string | null;
    ready: boolean;
    writing_style: boolean;
  } | null;
  writing_style: string | null;
  /** The languages the user dictates in, as ISO codes in the order picked;
      never empty. Kept across speech models. */
  dictation_languages: string[];
  /** Whether the speech model finds the language itself instead. */
  auto_detect_language: boolean;
  devices: Device[];
  /** The apps that use the server, in the order they were added. */
  apps: App[];
  pairing: boolean;
  pairing_digits: boolean;
  /** The owner's own cleanup instructions; a part left alone is null. */
  instructions: Instructions;
  /** The server's own. */
  own_instructions: Instructions<string>;
  /** Whether the style follows where the user dictates. */
  automatic_styling: boolean;
  /** The style of each category but Everything else, which is
      `writing_style`; null is the default. */
  category_styles: Partial<
    Record<Exclude<Category, "everything_else">, string | null>
  >;
  /** The apps and websites dictated in since the server started, then the
      others the owner chose for. */
  places: Place[];
};

export type Connection = { key: string; address: string | null };
export type PairingCode = { code: string; link: string; expires_in: number };

/** The provider id of the models on this computer. */
export const LOCAL = "local";

export async function api<Reply = unknown>(
  method: string,
  path: string,
  body?: unknown,
): Promise<Reply> {
  const response = await fetch(path, {
    method,
    headers: body === undefined ? {} : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) throw new Error(await response.text());
  const type = response.headers.get("Content-Type") ?? "";
  return (type.includes("json") ? response.json() : response.text()) as Reply;
}

/** Runs a change and says so when it fails. Resolves to its reply, or to
    nothing when it failed. */
export async function run<Reply>(
  action: () => Promise<Reply>,
): Promise<Reply | undefined> {
  try {
    return await action();
  } catch (error) {
    console.error(error);
    toast.error("Something went wrong");
    return undefined;
  }
}

// The status ----------------------------------------------------------------

type Shown = {
  status: Status | null;
  /** Whether the server answers. */
  running: boolean;
  /** The downloads this page asked for: each is put in use once it is
      there. */
  wanted: ReadonlyMap<string, { asked: number; seen: boolean }>;
};

let shown: Shown = {
  status: null,
  running: false,
  wanted: new Map(),
};
const listeners = new Set<() => void>();

function set(change: Partial<Shown>) {
  shown = { ...shown, ...change };
  for (const listener of listeners) listener();
}

/** What the server last said, drawn again whenever it changes. */
export function useServer(): Shown {
  const now = useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => shown,
  );
  // A model that waits to be deleted shows as not on this computer.
  const hidden = useHiddenDeletes();
  return useMemo(() => {
    if (!now.status || hidden.size === 0) return now;
    const models = now.status.models.map((model) =>
      hidden.has(deleteKey("model", model.id))
        ? { ...model, installed: false }
        : model,
    );
    return { ...now, status: { ...now.status, models } };
  }, [now, hidden]);
}

/** How long a download may take to show in the status before it counts as
    stopped. */
const DOWNLOAD_GRACE = 2000;

/** Shows a new status, and uses each download this page asked for once it
    is there. */
export function show(status: Status) {
  const wanted = new Map(shown.wanted);
  const ready: Model[] = [];
  for (const [id, download] of wanted) {
    const model = status.models.find((one) => one.id === id);
    if (model?.downloading != null) {
      wanted.set(id, { ...download, seen: true });
    } else if (model?.installed) {
      wanted.delete(id);
      ready.push(model);
    } else if (
      !model ||
      download.seen ||
      Date.now() - download.asked > DOWNLOAD_GRACE
    ) {
      wanted.delete(id);
      toast.error(`Couldn’t download ${model?.name ?? "the model"}`);
    }
  }
  // Something cleans up again: a later "off" is a new choice.
  if (status.cleanup) kept.set(NO_CLEANUP, null);
  set({ status, running: true, wanted });
  for (const model of ready) void use(model);
}

/** Follows the server's status: at once, then whenever it changes. The
    browser asks again by itself when the server was away. */
export function follow() {
  const events = new EventSource("/v1/events");
  events.addEventListener("status", (event) =>
    show(JSON.parse((event as MessageEvent<string>).data) as Status),
  );
  events.addEventListener("error", () => set({ running: false }));
}

// What the owner changes ------------------------------------------------------

/** Changes what is in use, and shows the server's new status at once. */
export async function change(settings: Record<string, unknown>) {
  const changed = await run(() => api<Status>("PUT", "/v1/settings", settings));
  if (changed) show(changed);
  return changed;
}

/** Forgets the downloads of `kind` that wait to be used: a newer choice is
    the one that counts. They go on, and are there to use. */
function forget(kind: Model["kind"]) {
  const wanted = new Map(shown.wanted);
  for (const id of wanted.keys())
    if (shown.status?.models.find((one) => one.id === id)?.kind === kind)
      wanted.delete(id);
  set({ wanted });
}

/** Puts a downloaded model in use. A speech model is also loaded, so the
    first dictation does not wait for it. */
async function use(model: Model) {
  forget(model.kind);
  if (model.kind === "text") {
    await change({ cleanup_provider: LOCAL, cleanup_model: model.id });
  } else if (
    await change({ speech_model: model.id, cloud: { speech: "local" } })
  ) {
    api("POST", "/v1/warm", { provider: "speech", model: model.id }).catch(
      () => {},
    );
  }
}

/** Uses a model, after its download when it is not here yet: whoever picks
    a model wants it, also one whose download runs already. */
export async function pick(model: Model) {
  // A model that waits to be deleted is still here: picking it keeps it.
  // One whose file goes right now can be picked once it is gone.
  if (isBeingDeleted(deleteKey("model", model.id))) return;
  const kept = keepItem(deleteKey("model", model.id));
  if (model.installed || kept) return use(model);
  if (shown.wanted.has(model.id)) return;
  forget(model.kind);
  const running = model.downloading != null;
  set({
    wanted: new Map(shown.wanted).set(model.id, {
      asked: Date.now(),
      seen: running,
    }),
  });
  // A download that runs already is only wanted again.
  if (running) return;
  // The server's yes is an empty reply; only a failure is nothing at all.
  if ((await run(() => api("POST", `/v1/models/${model.id}`))) === undefined) {
    const wanted = new Map(shown.wanted);
    wanted.delete(model.id);
    set({ wanted });
  }
  // A download that never showed in the status has stopped.
  setTimeout(() => shown.status && show(shown.status), DOWNLOAD_GRACE + 100);
}

/** Stops a model's download. */
export function remove(model: Model) {
  const wanted = new Map(shown.wanted);
  wanted.delete(model.id);
  set({ wanted });
  return run(() => api("DELETE", `/v1/models/${model.id}`));
}

/** Deletes a model's file, with Undo: the model shows as deleted at once,
    and its file goes when Undo's time is over, unless the model is in use
    by then. */
export function removeWithUndo(model: Model) {
  deleteWithUndo({
    key: deleteKey("model", model.id),
    title: `Deleted “${model.name}”`,
    undo: "Undo",
    run: async () => {
      try {
        const { removed } = await api<{ removed: boolean }>(
          "DELETE",
          `/v1/models/${model.id}/unused`,
        );
        // Removed: shown so at once, ahead of the server's next status.
        const before = shown.status;
        // Chosen meanwhile, here or on another device: it stays.
        if (!removed) toast.info(`${model.name} is in use, so it was kept`);
        else if (before)
          show({
            ...before,
            models: before.models.map((one) =>
              one.id === model.id ? { ...one, installed: false } : one,
            ),
          });
        return null;
      } catch (error) {
        console.error(error);
        return "Something went wrong";
      }
    },
  });
}

/** Uses one of the owner's AI plans to clean up. */
export function cleanWithPlan(provider: Provider) {
  forget("text");
  return change({ cleanup_provider: provider.id });
}

// The owner turned cleanup off, or skipped it: the setup card stops asking.
// Its name from before the rename, so that answer is kept.
const NO_CLEANUP = "servermate-no-cleanup";

const kept = {
  get(key: string) {
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  },
  set(key: string, value: string | null) {
    try {
      if (value === null) localStorage.removeItem(key);
      else localStorage.setItem(key, value);
    } catch {
      // A browser that keeps nothing asks again; nothing else is lost.
    }
  },
};

export const cleanupSkipped = () => kept.get(NO_CLEANUP) === "1";

export function skipCleanup() {
  kept.set(NO_CLEANUP, "1");
  set({});
}

/** Turns cleanup off, or keeps it off as the owner's choice. */
export async function turnCleanupOff() {
  forget("text");
  if (!shown.status?.cleanup) return skipCleanup();
  const changed = await run(() =>
    api<Status>("PUT", "/v1/settings", {
      cleanup_provider: "",
      cleanup_model: "",
    }),
  );
  if (!changed) return;
  // Before the new status shows, so the setup card does not ask again.
  kept.set(NO_CLEANUP, "1");
  show(changed);
}

// The apps ------------------------------------------------------------------

/** Changes an app's own values; `null` puts one back to its default. */
export async function changeApp(app: App, values: Record<string, unknown>) {
  const changed = await run(() =>
    api<App>("PUT", `/v1/apps/${app.id}/values`, values),
  );
  const before = shown.status;
  if (changed && before)
    show({
      ...before,
      apps: before.apps.map((one) => (one.id === changed.id ? changed : one)),
    });
  return changed;
}

/** Picks a model for an app's model control, and downloads it when it is
    not here yet. */
export async function pickForApp(app: App, key: string, model: Model) {
  if (!(await changeApp(app, { [key]: model.id }))) return;
  if (!model.installed && model.downloading == null) await download(model);
}

/** Removes an app and its values from the server. */
export function removeApp(app: App) {
  return run(() => api("DELETE", `/v1/apps/${app.id}`));
}

/** Downloads a model to this computer, without putting it in use. */
export function download(model: Model) {
  return run(() => api("POST", `/v1/models/${model.id}`));
}

// Signing in to an AI plan -----------------------------------------------------

/** Starts the ChatGPT sign-in in a new browser tab. Once signed in, the
    owner can choose ChatGPT. */
export async function signInToChatGPT() {
  // The tab opens with the click, before the server answers, so the
  // browser does not take it for a pop-up.
  const tab = window.open("about:blank", "_blank");
  const started = await run(() =>
    api<{ url: string }>("POST", "/v1/text/chatgpt/sign-in"),
  );
  if (!started) return tab?.close();
  // The browser kept the tab shut: the page opens here instead.
  if (!tab) return location.assign(started.url);
  tab.opener = null;
  tab.location = started.url;
}

export function signOutOfChatGPT() {
  return run(() => api("DELETE", "/v1/text/chatgpt/sign-in"));
}

/** Signs in to ChatGPT through ServeMate's isolated local Codex CLI profile. */
export function signInToCodex() {
  return run(() => api("POST", "/v1/codex/account"));
}

/** Signs out of ServeMate's isolated local Codex CLI profile. */
export function signOutOfCodex() {
  return run(() => api("DELETE", "/v1/codex/account"));
}

/** Starts signing in to a plan that signs in with a code, Claude Code or
    Antigravity: its sign-in page opens in a new tab and shows a code at the
    end, which `finishSignIn` brings back. Resolves to the page, or to
    nothing when the sign-in did not start. */
export async function startSignIn(provider: Provider) {
  // The tab opens with the click, before the server answers, so the
  // browser does not take it for a pop-up.
  const tab = window.open("about:blank", "_blank");
  const started = await run(() =>
    api<{ url: string }>("POST", `/v1/text/${provider.id}/sign-in`),
  );
  if (!started) {
    tab?.close();
    return undefined;
  }
  // A browser that kept the tab shut: the owner opens the page by hand.
  if (tab) {
    tab.opener = null;
    tab.location = started.url;
  }
  return started.url;
}

/** Finishes signing in with the code the sign-in page showed. Resolves to
    whether the plan took it. */
export async function finishSignIn(provider: Provider, code: string) {
  try {
    await api("PUT", `/v1/text/${provider.id}/sign-in`, { code });
    return true;
  } catch (error) {
    console.error(error);
    return false;
  }
}

export function signOutOfAntigravity() {
  return run(() => api("DELETE", "/v1/text/antigravity/sign-in"));
}

/** Installs a plan's program with its maker's official installer. The
    status shows it installing. Resolves to whether it started. */
export async function install(provider: Provider) {
  return (
    (await run(() => api("POST", `/v1/text/${provider.id}/install`))) !==
    undefined
  );
}

/** Asks the providers about themselves again: the owner may just have
    installed Claude Code or Antigravity, or signed in to Claude Code in a
    terminal. */
export async function checkAgain() {
  const checked = await run(() => api<Status>("POST", "/v1/text/check"));
  if (checked) show(checked);
}

// Reading the status ----------------------------------------------------------

/** How far `model`'s download is, 0 to 1; null when none runs. */
export function downloading(model: Model, wanted: Shown["wanted"]) {
  return model.downloading ?? (wanted.has(model.id) ? 0 : null);
}

/** A saved style name as one of the styles: an old `casual` is very
    casual. */
function styleNamed(name: string | null | undefined): Style | null {
  if (name === "casual") return "semi_casual";
  return STYLES.find(([id]) => id === name)?.[0] ?? null;
}

/** The writing style in use: the kept one, or the usual one. It is also
    Everything else's. */
export function styleInUse(status: Status): Style {
  return styleNamed(status.writing_style) ?? "semi_formal";
}

/** The style of each category, until the owner picks one. */
const CATEGORY_DEFAULTS = {
  email: "formal",
  work_chat: "semi_formal",
  personal_chat: "semi_casual",
} as const;

/** The style a category is cleaned up with. */
export function categoryStyle(status: Status, category: Category): Style {
  if (category === "everything_else") return styleInUse(status);
  return (
    styleNamed(status.category_styles[category]) ?? CATEGORY_DEFAULTS[category]
  );
}

/** Picks a category's style. Everything else's is the writing style. */
export function pickCategoryStyle(category: Category, style: Style) {
  return change(
    category === "everything_else"
      ? { writing_style: style }
      : { category_styles: { [category]: style } },
  );
}

/** Whether the cleanup in use follows a writing style: a ready AI plan, or
    a local model that knows the styles. */
export function followsStyle(status: Status) {
  const cleanup = status.cleanup;
  if (cleanup?.provider === LOCAL) return cleanup.writing_style;
  return status.text.some(
    (one) => one.kind === "chat" && one.id === cleanup?.provider && one.ready,
  );
}

export const categoryName = (category: Category) =>
  CATEGORIES.find(([id]) => id === category)?.[1] ?? category;

export function speechWithPlan(id: string) {
  forget("speech");
  return change({ cloud: { speech: id } });
}
export async function saveKey(id: string, key: string | null) {
  const status = await run(() =>
    api<Status>("PUT", "/v1/api/" + id + "/key", { key }),
  );
  if (status) show(status);
  return !!status;
}

export function signOutOfClaude() {
  return run(() => api("DELETE", "/v1/text/claude_code/sign-in"));
}
