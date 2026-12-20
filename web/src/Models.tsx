import {
  api,
  available,
  brand,
  method,
  Fast,
  KeyDialog,
  KeyField,
  useRoutes,
} from "@/components/shared/CloudControls";
import {
  MoreHorizontalIcon,
  RefreshIcon,
  SignOutIcon,
} from "@/components/icons/sf";
import { saveKey, speechWithPlan, signOutOfClaude } from "./server";
import { useState } from "react";
import {
  Menu,
  MenuTrigger,
  MenuPanel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuItem,
} from "@/components/ui/Menu";
import { Button } from "@/components/shadcn/button";
import { fieldChrome } from "@/components/shared/dialogChrome";
import {
  languageNames,
  LanguagesDropdown,
} from "@/components/shared/LanguagesPicker";
import {
  LanguageList,
  ModelAction,
  ModelDetails,
  ModelDropdown,
  ModelMeters,
  modelTag,
  percent,
  shownDay,
  type Extra,
  type ModelMark,
} from "@/components/shared/ModelDropdown";
import { Group, Picker, Row } from "@/components/shared/SettingsRows";
import { Window } from "./parts";
import { ImportModel } from "./ImportModel";
import {
  change,
  changeApp,
  checkAgain,
  cleanupSkipped,
  cleanWithPlan,
  download,
  downloading,
  finishSignIn,
  install,
  LOCAL,
  pick,
  pickForApp,
  remove,
  removeWithUndo,
  signInToChatGPT,
  signInToCodex,
  signOutOfAntigravity,
  signOutOfChatGPT,
  signOutOfCodex,
  startSignIn,
  turnCleanupOff,
  useServer,
  type App,
  type Control,
  type Model,
  type Provider,
  type Status,
} from "./server";

const names = languageNames("en");
/** The choice that turns cleanup off. */
const OFF = "off";
/** Each plan by the name its owner knows it by. */
const planName = (p: Provider) => brand(p.id);
function useConnections(
  status: Status,
  speech: boolean,
  onSigningIn: (s: SigningIn) => void,
  opened: Partial<Opened>,
) {
  const [open, setOpen] = useState(false);
  const onOpenChange = opened.onOpenChange ?? setOpen;
  const [keyFor, setKeyFor] = useState<Provider | null>(null);
  const active = speech ? status.cloud?.speech : status.cleanup?.provider;
  const choose = (id: string) => {
    const p = status.text.find((p) => p.id === id);
    if (p) void (speech ? speechWithPlan(id) : cleanWithPlan(p));
  };
  const groups = useRoutes(status.text, speech, active, choose);
  const find = (id: string) => groups.find((g) => g.id === id);
  const details = (item: string) => {
    const group = find(item);
    if (!group) return null;
    const { provider: p, switcher } = group;
    const id = p.id;
    const meters = speech
      ? [
          { label: "Speed", value: id === "codex" ? 1 : "Varies" },
          { label: "Accuracy", value: id === "codex" ? 5 : "Varies" },
          {
            label: "Languages",
            value:
              id === "gemini_api" ? "88" : id === "codex" ? "15+" : "Multiple",
          },
        ]
      : status.plan.meters;
    return (
      <ModelDetails
        name={brand(id)}
        action={
          !api(id) && (
            <div className="flex items-center">
              {p.install && !isNotInstalled(p) && (
                <Button
                  size="none"
                  variant="ghost"
                  className="size-6"
                  title="Refresh"
                  aria-label="Refresh"
                  onClick={() => void checkAgain()}
                >
                  <RefreshIcon />
                </Button>
              )}
              {p.ready && (
                <Button
                  size="none"
                  variant="ghost"
                  className="size-6"
                  aria-label="Sign out"
                  title="Sign out"
                  onClick={() => void signOut(p, status)}
                >
                  <SignOutIcon />
                </Button>
              )}
            </div>
          )
        }
      >
        <div className="mb-2">{switcher}</div>
        <ModelMeters meters={meters} yes="Yes" no="No" />
        {!speech && (
          <Fast
            provider={p}
            model={p.id === active ? status.cleanup?.model : null}
            change={change}
          />
        )}
        {api(id) ? (
          <KeyField
            provider={p}
            open={() => {
              onOpenChange(false);
              setKeyFor(p);
            }}
          />
        ) : (
          (!p.ready ||
            (speech && !p.dictation_model) ||
            hasUpdate(p) ||
            p.install?.failed ||
            p.install?.installing) && (
            <div className="mt-2 flex flex-col gap-1 border-t border-border pt-2 text-xs text-text-muted">
              {!p.ready && <span>{planCaption(p)}</span>}
              {speech && p.ready && !p.dictation_model && (
                <span>Speech unavailable</span>
              )}
              <PlanAction provider={p} onSigningIn={onSigningIn} />
            </div>
          )
        )}
      </ModelDetails>
    );
  };
  return {
    opened: { open: opened.open ?? open, onOpenChange },
    choose: (id: string) => choose(find(id)!.provider.id),
    selected: groups.find((g) => g.selected)?.id,
    details,
    canChoose: (id: string) => {
      const p = find(id)?.provider;
      return !p || available(p, speech);
    },
    items: groups.map(({ id, name, selected }) => ({
      id,
      name,
      mark: selected ? ("in-use" as const) : null,
    })),
    modal: keyFor && (
      <KeyDialog
        provider={keyFor}
        close={() => setKeyFor(null)}
        save={async (key) => {
          if (!(await saveKey(keyFor.id, key))) return false;
          if (key) choose(keyFor.id);
          return true;
        }}
      />
    ),
  };
}

/** The models on this computer and the owner's AI plans: one pool that
    every app uses. Downloads and sign-ins happen here; what each app uses
    is in its own section. */
export function ModelLibrary({
  status,
  onSigningIn,
}: {
  status: Status;
  onSigningIn: (signingIn: SigningIn) => void;
}) {
  const [managing, setManaging] = useState(false);
  const here = status.models.filter((model) => model.installed).length;
  const [keyFor, setKeyFor] = useState<Provider | null>(null);
  const groups = useRoutes(status.text, false, null, () => {});
  return (
    <>
      <Group title="On this computer">
        <Row title="Downloaded models" caption={`${here} downloaded`}>
          <Button size="row" onClick={() => setManaging(true)}>
            Manage
          </Button>
        </Row>
        <ImportModel />
      </Group>
      {groups.length > 0 && (
        <Group title="AI plans">
          {groups.map(({ name, provider: p, routes, select }) => (
            <Row key={name} title={name} caption={planCaption(p)}>
              <div className="flex items-center gap-2">
                {api(p.id) ? (
                  <Button size="row" onClick={() => setKeyFor(p)}>
                    {p.ready ? "Manage key" : "Enter API key"}
                  </Button>
                ) : (
                  <PlanAction
                    key={p.id}
                    provider={p}
                    onSigningIn={onSigningIn}
                    status={status}
                  />
                )}
                {routes.length > 1 && (
                  <Menu>
                    <MenuTrigger
                      aria-label={`${name} options`}
                      render={
                        <Button
                          size="none"
                          className="size-[30px] text-text-muted"
                        />
                      }
                    >
                      <MoreHorizontalIcon />
                    </MenuTrigger>
                    <MenuPanel label={`${name} options`}>
                      <div className="px-2.5 py-1.5 text-eyebrow text-text-muted">
                        Connect with
                      </div>
                      <MenuRadioGroup
                        aria-label="Connect with"
                        value={p.id}
                        onValueChange={(id) => {
                          const next = routes.find((route) => route.id === id);
                          if (!next) return;
                          select(next.id);
                          if (api(next.id) && !next.ready) setKeyFor(next);
                        }}
                      >
                        {routes.map((route) => (
                          <MenuRadioItem key={route.id} value={route.id}>
                            {method(route.id)}
                          </MenuRadioItem>
                        ))}
                      </MenuRadioGroup>
                      {p.ready && !api(p.id) && needsUpdate(p) && (
                        <MenuItem onSelect={() => void signOut(p, status)}>
                          Sign out
                        </MenuItem>
                      )}
                    </MenuPanel>
                  </Menu>
                )}
              </div>
            </Row>
          ))}
        </Group>
      )}
      {keyFor && (
        <KeyDialog
          provider={keyFor}
          close={() => setKeyFor(null)}
          save={(key) => saveKey(keyFor.id, key)}
        />
      )}
      {managing && (
        <LibraryWindow status={status} onClose={() => setManaging(false)} />
      )}
    </>
  );
}

/** Whether a provider's local CLI program is missing from this computer. */
function isNotInstalled(provider: Provider) {
  return provider.action === "install" || provider.problem === "not_installed";
}

function hasUpdate(provider: Provider) {
  return (
    !!provider.latest_version && provider.latest_version !== provider.version
  );
}

/** How a plan stands, in a few words. */
function planCaption(provider: Provider) {
  if (api(provider.id))
    return provider.ready ? "API key saved" : "No API key saved";
  const missing = isNotInstalled(provider);
  if (provider.install?.installing)
    return missing ? "Installing…" : "Updating…";
  if (provider.install?.failed && (missing || provider.ready))
    return missing ? "Could not install" : "Could not update";
  if (provider.ready) {
    const base = provider.account ?? "Signed in";
    if (needsUpdate(provider)) return `${base} · Update available`;
    return `${base} · ${method(provider.id)}`;
  }
  if (missing) return "Not installed";
  if (provider.problem === "not_signed_in" || provider.action === "sign_in")
    return "Not signed in";
  return "Not available";
}

function needsUpdate(provider: Provider) {
  return provider.install && (hasUpdate(provider) || provider.install.failed);
}

/** Model pickers already have a sign-out icon. The library uses the row button. */
function PlanAction({
  provider,
  onSigningIn,
  status,
}: {
  provider: Provider;
  onSigningIn: (signingIn: SigningIn) => void;
  status?: Status;
}) {
  const [busy, setBusy] = useState(false);
  const missing = isNotInstalled(provider);
  const installing = provider.install?.installing;
  if (
    installing ||
    (missing && provider.install) ||
    (provider.ready && needsUpdate(provider))
  )
    return (
      <Button
        size="row"
        disabled={busy || installing}
        title={provider.install?.command}
        onClick={async () => {
          setBusy(true);
          await install(provider);
          setBusy(false);
        }}
      >
        {installing
          ? missing
            ? "Installing…"
            : "Updating…"
          : provider.install?.failed
            ? "Retry"
            : missing
              ? "Install"
              : "Update"}
      </Button>
    );

  if (provider.ready)
    return status ? (
      <Button size="row" onClick={() => signOut(provider, status)}>
        Sign out
      </Button>
    ) : null;
  if (provider.action === "sign_in")
    return (
      <Button
        size="row"
        disabled={busy}
        onClick={async () => {
          if (provider.id === "chatgpt") return void signInToChatGPT();
          setBusy(true);
          if (provider.id === "codex") await signInToCodex();
          else {
            const page = await startSignIn(provider);
            if (page) onSigningIn({ provider, page });
          }
          setBusy(false);
        }}
      >
        {busy
          ? provider.id === "codex"
            ? "Signing in…"
            : "Getting ready…"
          : "Sign in"}
      </Button>
    );
  return (
    <Button size="row" onClick={() => void checkAgain()}>
      Check again
    </Button>
  );
}

/** Every model this server offers, by kind, to download or delete. A model
    in use is kept: the server refuses to delete it. */
function LibraryWindow({
  status,
  onClose,
}: {
  status: Status;
  onClose: () => void;
}) {
  const { wanted } = useServer();
  const list = (title: string, kind: Model["kind"]) => (
    <Group title={title}>
      {status.models
        .filter((model) => model.kind === kind)
        .map((model) => {
          const part = downloading(model, wanted);
          return (
            <Row
              key={model.id}
              title={model.name}
              caption={
                part != null
                  ? `Downloading ${percent(part)}`
                  : model.retires
                    ? `Retires on ${shownDay(model.retires, "en")}`
                    : model.installed
                      ? "Downloaded"
                      : undefined
              }
            >
              {part != null ? (
                <Button
                  size="row"
                  aria-label={`Stop downloading ${model.name}`}
                  onClick={() => void remove(model)}
                >
                  Cancel
                </Button>
              ) : model.installed ? (
                <Button
                  size="row"
                  aria-label={`Delete ${model.name}`}
                  onClick={() => removeWithUndo(model)}
                >
                  Delete
                </Button>
              ) : (
                <Button
                  size="row"
                  aria-label={`Download ${model.name}`}
                  onClick={() => void download(model)}
                >
                  Download
                </Button>
              )}
            </Row>
          );
        })}
    </Group>
  );
  return (
    <Window title="Downloaded models" width={480} onClose={onClose}>
      <div className="min-h-0 space-y-5 overflow-y-auto">
        {list("Speech", "speech")}
        {list("Text", "text")}
      </div>
    </Window>
  );
}

type Opened = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
};

/** A model's mark in a list: how far its download is, a tick when it is in
    use, or a download mark when it is not here yet. */
function markOf(
  model: Model,
  inUse: boolean,
  wanted: ReturnType<typeof useServer>["wanted"],
): ModelMark {
  const part = downloading(model, wanted);
  if (part != null) return part;
  if (inUse) return "in-use";
  return model.installed ? null : "download";
}

/** A model's row in a list: its name, its mark, and whether it is new or
    deprecated. */
const choiceOf = (
  model: Model,
  inUse: boolean,
  wanted: ReturnType<typeof useServer>["wanted"],
) => ({
  id: model.id,
  name: model.name,
  mark: markOf(model, inUse, wanted),
  tag: modelTag(model, { new: "New", deprecated: "Deprecated" }),
});

/** What the trigger of a model dropdown shows: the model to use once its
    download is done, with how far it is, or `name`. */
function useTrigger(models: Model[], name: string | null) {
  const { wanted } = useServer();
  const getting = models.find((model) => wanted.has(model.id));
  const part = getting ? downloading(getting, wanted) : null;
  return {
    progress: part,
    trigger: getting ? (
      <>
        {getting.name}{" "}
        <span className="font-normal text-text-muted tabular-nums">
          {percent(part ?? 0)}
        </span>
      </>
    ) : (
      (name ?? (
        <span className="font-normal text-text-muted">Choose a model</span>
      ))
    ),
  };
}

/** The details of a model on this computer, with Delete, or Cancel while it
    downloads. */
function LocalDetails({
  model,
  inUse,
  extra,
}: {
  model: Model;
  inUse: boolean;
  extra?: Extra;
}) {
  const { wanted } = useServer();
  const action =
    downloading(model, wanted) != null ? (
      <ModelAction
        kind="cancel"
        label={`Stop downloading ${model.name}`}
        onClick={() => void remove(model)}
      />
    ) : (
      model.installed &&
      !inUse && (
        <ModelAction
          kind="delete"
          label={`Delete ${model.name}`}
          onClick={() => removeWithUndo(model)}
        />
      )
    );
  return (
    <ModelDetails
      name={model.name}
      action={action}
      warning={
        model.retires &&
        `Retires on ${shownDay(model.retires, "en")}. Your selection stays the same.`
      }
    >
      <ModelMeters
        meters={model.meters}
        yes="Yes"
        no="No"
        opens={extra && { label: "Languages", ...extra }}
      />
    </ModelDetails>
  );
}

export function SpeechDropdown({
  status,
  onSigningIn,
  label,
  ...opened
}: {
  status: Status;
  label: string;
  onSigningIn: (s: SigningIn) => void;
} & Partial<Opened>) {
  const { wanted } = useServer();
  const models = status.models.filter((model) => model.kind === "speech");
  const used = models.find((model) => model.id === status.speech);
  const routes = useConnections(status, true, onSigningIn, opened);
  const active = status.cloud?.speech === "local" ? null : status.cloud?.speech;
  const { trigger, progress } = useTrigger(
    models,
    active ? brand(active) : (used?.name ?? null),
  );
  const model = (id: string) => models.find((one) => one.id === id);
  return (
    <>
      {routes.modal}
      <ModelDropdown
        label={label}
        // As for cleanup: a model asked for is the choice until it is there.
        value={
          models.find((one) => wanted.has(one.id))?.id ??
          routes.selected ??
          used?.id ??
          null
        }
        canChoose={routes.canChoose}
        choices={[
          {
            label: "On this computer",
            items: models.map((one) =>
              choiceOf(one, !active && one === used, wanted),
            ),
          },
          { label: "Your AI accounts", items: routes.items },
        ]}
        trigger={trigger}
        progress={progress}
        details={(id, extra) => {
          const about = model(id);
          if (!about) return routes.details(id);
          return (
            about && (
              <LocalDetails
                model={about}
                inUse={about === used}
                extra={extra}
              />
            )
          );
        }}
        extra={(id) => {
          const languages = model(id)?.languages ?? [];
          return (
            languages.length > 0 && (
              <LanguageList
                heading={`${languages.length} languages`}
                names={languages.map(names.name)}
              />
            )
          );
        }}
        onChoose={(id) => {
          const chosen = model(id);
          if (chosen) void pick(chosen);
          else routes.choose(id);
        }}
        {...routes.opened}
      />
    </>
  );
}

/** The languages the user dictates in, of those the speech model in use
    knows (`offered`). Picks it does not know stay saved for the models
    that do. */
export function DictationLanguages({
  status,
  offered,
}: {
  status: Status;
  offered: string[];
}) {
  const saved = status.dictation_languages;
  const known = saved.filter((code) => offered.includes(code));
  // None of the picks is this model's: it finds the language itself, as
  // dictation does. Its first language stands in, and is saved with the
  // picks once the owner picks.
  const fallback = offered.includes("en") ? "en" : offered[0];
  const base = known.length ? saved : [...saved, fallback];
  const picks = known.length ? known : [fallback];
  return (
    <Row title="Languages">
      <LanguagesDropdown
        offered={offered}
        picks={picks}
        auto={status.auto_detect_language || !known.length}
        names={names}
        text={{
          label: "Languages",
          autoDetect: "Auto-detect",
          search: `Search ${offered.length} languages`,
          noneFound: "No language found",
        }}
        onToggle={(code) =>
          change({
            dictation_languages: picks.includes(code)
              ? base.filter((one) => one !== code)
              : [...base, code],
          })
        }
        onAuto={(on) =>
          change({
            auto_detect_language: on,
            ...(on ? {} : { dictation_languages: base }),
          })
        }
      />
    </Row>
  );
}

export function CleanupDropdown({
  status,
  label,
  onSigningIn,
  ...opened
}: {
  status: Status;
  label: string;
  onSigningIn: (signingIn: SigningIn) => void;
} & Partial<Opened>) {
  const { wanted } = useServer();
  const cleanup = status.cleanup;
  const models = status.models.filter((model) => model.kind === "text");

  const local = cleanup?.provider === LOCAL;
  const usedModel = local
    ? models.find((model) => model.id === cleanup.model)
    : undefined;

  const routes = useConnections(status, false, onSigningIn, opened);
  // A model asked for is the choice until it is there, so what was in use,
  // Off among them, can be chosen again meanwhile. Nothing cleans up: "Off"
  // is ticked once the owner chose it.
  const value =
    models.find((one) => wanted.has(one.id))?.id ??
    (cleanup
      ? local
        ? (usedModel?.id ?? null)
        : (routes.selected ?? null)
      : cleanupSkipped()
        ? OFF
        : null);
  const { trigger, progress } = useTrigger(
    models,
    cleanup
      ? (usedModel?.name ?? (local ? null : brand(cleanup.provider)))
      : "Off",
  );
  const model = (id: string) => models.find((one) => one.id === id);

  return (
    <>
      {routes.modal}
      <ModelDropdown
        label={label}
        value={value}
        choices={[
          {
            label: "On this computer",
            items: models.map((one) =>
              choiceOf(one, one === usedModel, wanted),
            ),
          },
          {
            label: "Your AI accounts",
            items: routes.items,
          },
          {
            items: [
              { id: OFF, name: "Off", mark: value === OFF ? "in-use" : null },
            ],
          },
        ]}
        trigger={trigger}
        progress={progress}
        details={(id) => {
          const about = model(id);
          if (about)
            return <LocalDetails model={about} inUse={about === usedModel} />;
          if (id !== OFF) return routes.details(id);
          return (
            <ModelDetails name="Off">
              <p className="m-0 text-[13px] text-text-muted">
                Your words go in as you said them.
              </p>
            </ModelDetails>
          );
        }}
        canChoose={routes.canChoose}
        onChoose={(id) => {
          const chosen = model(id);
          if (chosen) void pick(chosen);
          else if (id !== OFF) routes.choose(id);
          else void turnCleanupOff();
        }}
        {...routes.opened}
      />
    </>
  );
}

/** A sign-in that waits for a code: the plan's and the page that shows it. */
export type SigningIn = { provider: Provider; page: string };

/** The sign-in of Claude Code or Antigravity, as in T3 Code, once its page
    opened in another tab: the code the page shows is pasted here. */
export function CodeSignIn({
  signingIn: { provider, page },
  onClose,
}: {
  signingIn: SigningIn;
  onClose: () => void;
}) {
  const [code, setCode] = useState("");
  const [sending, setSending] = useState(false);
  const [failed, setFailed] = useState(false);
  const host = new URL(page).host;
  const send = async () => {
    setSending(true);
    const done = await finishSignIn(provider, code);
    setSending(false);
    if (!done) return setFailed(true);
    onClose();
  };
  return (
    <Window
      title={`Sign in to ${planName(provider)}`}
      width={440}
      onClose={onClose}
    >
      <p className="m-0 text-caption text-text-muted">
        {host} shows a code when you finish. Paste it here.
      </p>
      <form
        className="flex flex-col gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (code.trim() && !sending) void send();
        }}
      >
        <input
          autoFocus
          aria-label={`Code from ${host}`}
          placeholder="Your code"
          value={code}
          onChange={(event) => {
            setCode(event.target.value);
            setFailed(false);
          }}
          className={`${fieldChrome} block w-full px-3 py-2 text-caption text-text-primary outline-none`}
        />
        {failed && (
          <p role="alert" className="m-0 text-caption text-error">
            Could not sign in. Try again.
          </p>
        )}
        <div className="flex items-center gap-3">
          <Button
            type="button"
            variant="link"
            size="inline"
            className="-ms-1.5"
            onClick={() => window.open(page, "_blank", "noopener")}
          >
            Open again
          </Button>
          <Button
            type="button"
            variant="link"
            size="inline"
            className="me-auto"
            onClick={() => void navigator.clipboard.writeText(page)}
          >
            Copy link
          </Button>
          <Button type="button" onClick={onClose}>
            Cancel
          </Button>
          <Button
            type="submit"
            variant="primary"
            disabled={!code.trim() || sending}
          >
            {sending ? "Checking your sign-in…" : "Finish"}
          </Button>
        </div>
      </form>
    </Window>
  );
}

/** The plan that cleans up, when one does and is signed in. */
export function cleanupPlan(status: Status) {
  const cleanup = status.cleanup;
  return status.text.find(
    (one) => one.kind === "chat" && one.id === cleanup?.provider && one.ready,
  );
}

/** A model of the shared pool for an app's own `model` control: one of the
    models on this computer, or none. Picking one that is not here yet
    downloads it. */
export function AppModelDropdown({
  status,
  app,
  control,
}: {
  status: Status;
  app: App;
  control: Extract<Control, { kind: "model" }>;
}) {
  const { wanted } = useServer();
  const models = status.models.filter((model) => model.kind === control.models);
  const value = app.values[control.key];
  const used = models.find((model) => model.id === value);
  const { trigger, progress } = useTrigger(
    used && downloading(used, wanted) != null ? [used] : [],
    used?.name ?? null,
  );
  const model = (id: string) => models.find((one) => one.id === id);
  return (
    <ModelDropdown
      label={control.label}
      value={used?.id ?? OFF}
      choices={[
        { items: models.map((one) => choiceOf(one, one === used, wanted)) },
        {
          items: [{ id: OFF, name: "None", mark: used ? null : "in-use" }],
        },
      ]}
      trigger={used ? trigger : "None"}
      progress={progress}
      details={(id) => {
        const about = model(id);
        return about ? (
          <LocalDetails model={about} inUse={about === used} />
        ) : (
          <ModelDetails name="None">
            <p className="m-0 text-[13px] text-text-muted">
              {app.name} uses no model here.
            </p>
          </ModelDetails>
        );
      }}
      onChoose={(id) => {
        const chosen = model(id);
        if (chosen) void pickForApp(app, control.key, chosen);
        else void changeApp(app, { [control.key]: null });
      }}
    />
  );
}

async function signOut(p: Provider, status: Status) {
  if (p.id === "claude_code") {
    if (
      window.confirm(
        "Sign out of Claude Code on this computer? Other apps using this login will also be signed out.",
      )
    )
      await signOutOfClaude();
    return;
  }
  if (
    status.cloud?.speech === p.id &&
    !(await change({ cloud: { speech: "local" } }))
  )
    return;
  if (p.id === "codex") await signOutOfCodex();
  if (p.id === "antigravity") await signOutOfAntigravity();
  if (p.id === "chatgpt") await signOutOfChatGPT();
}
