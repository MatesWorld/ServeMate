// Each app's section of the page, drawn from the controls the app declared
// (see `docs/apps.md`). An app sends data only: the page draws every
// control with its own parts, and shows the app's words as plain text.

import { useEffect, useId, useRef, useState } from "react";
import { Button } from "@/components/shadcn/button";
import { fieldChrome } from "@/components/shared/dialogChrome";
import {
  api,
  cleanupTip,
  SpeechRows,
  CleanupRows,
  combined,
  brand,
  Help,
} from "@/components/shared/CloudControls";
import { Group, Picker, Row, Setting } from "@/components/shared/SettingsRows";
import { Switch } from "@/components/ui/ToggleSwitch";
import { InstructionsWindow } from "./InstructionsWindow";
import {
  AppModelDropdown,
  CleanupDropdown,
  cleanupPlan,
  DictationLanguages,
  SpeechDropdown,
  type SigningIn,
} from "./Models";
import { Eyebrow } from "./parts";
import { AutomaticStyling } from "./Styling";
import {
  change,
  changeApp,
  followsStyle,
  removeApp,
  STYLES,
  styleInUse,
  type App,
  type Control,
  type Status,
} from "./server";

/** Every app that uses the server, each in its own section. */
export function Apps({
  status,
  onSigningIn,
}: {
  status: Status;
  onSigningIn: (signingIn: SigningIn) => void;
}) {
  if (status.apps.length === 0)
    return (
      <>
        <Eyebrow>Apps</Eyebrow>
        <p className="m-0 rounded-lg border border-border px-4 py-5 text-center text-caption text-text-muted">
          No app has connected yet. Each app that uses this server shows its
          settings here.
        </p>
      </>
    );
  return status.apps.map((app) => (
    // The space above each app's name, as above every other heading: as
    // its section's first child, the name gets none of its own.
    <section key={app.id} aria-label={app.name} className="mt-6">
      <Eyebrow>{app.name}</Eyebrow>
      <Group>
        {app.controls.map((control, index) => (
          <AppControl
            key={"key" in control ? control.key : `${control.kind}-${index}`}
            status={status}
            app={app}
            control={control}
            onSigningIn={onSigningIn}
          />
        ))}
        <RemoveApp app={app} />
      </Group>
    </section>
  ));
}

/** Remove, then a second press to confirm it or Cancel: removing erases
    the app's settings on this server. */
function RemoveApp({ app }: { app: App }) {
  const [asking, setAsking] = useState(false);
  const remove = useRef<HTMLButtonElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const captionId = useId();
  // Focus follows the question: to Cancel when it opens, back to Remove
  // when it closes.
  const wasAsking = useRef(false);
  useEffect(() => {
    if (asking) cancel.current?.focus();
    else if (wasAsking.current) remove.current?.focus();
    wasAsking.current = asking;
  }, [asking]);
  return (
    <Row
      title={`Remove ${app.name}`}
      caption={
        asking ? (
          <span id={captionId}>
            Erases {app.name}’s settings on this server. It comes back, with its
            defaults, when it connects again.
          </span>
        ) : (
          "It comes back, with its defaults, when it connects again"
        )
      }
    >
      {asking ? (
        <div
          role="group"
          aria-label={`Confirm removing ${app.name}`}
          className="flex w-[172px] gap-2"
          onKeyDown={(event) => {
            if (event.key === "Escape") setAsking(false);
          }}
        >
          <Button
            ref={cancel}
            className="flex-1"
            onClick={() => setAsking(false)}
          >
            Cancel
          </Button>
          {/* The only press an agent needs the owner's yes for. Pending
              until the server answers, so a second press sends nothing. */}
          <Button
            variant="primary"
            className="flex-1 bg-error text-text-on-error hover:bg-error hover:opacity-90 active:bg-error"
            aria-label={`Remove ${app.name} and its settings`}
            aria-describedby={captionId}
            data-agent-confirm={`Removes ${app.name} and its settings from this server`}
            onClick={() => removeApp(app)}
          >
            Remove
          </Button>
        </div>
      ) : (
        <Button
          ref={remove}
          size="row"
          aria-label={`Remove ${app.name}`}
          onClick={() => setAsking(true)}
        >
          Remove
        </Button>
      )}
    </Row>
  );
}

function AppControl({
  status,
  app,
  control,
  onSigningIn,
}: {
  status: Status;
  app: App;
  control: Control;
  onSigningIn: (signingIn: SigningIn) => void;
}) {
  switch (control.kind) {
    case "speech":
      return (
        <Setting
          row={
            <Row
              title={control.label}
              caption={
                status.cloud?.speech && status.cloud.speech !== "local"
                  ? "Paired devices use the local speech model."
                  : undefined
              }
            >
              <SpeechDropdown
                status={status}
                label={control.label}
                onSigningIn={onSigningIn}
              />
            </Row>
          }
        >
          <SpeechRows
            route={status.cloud?.speech}
            cloud={status.cloud}
            change={change}
            provider={status.text.find((p) => p.id === status.cloud?.speech)}
          />
        </Setting>
      );
    case "cleanup": {
      const plan = cleanupPlan(status);
      const route = status.cloud?.speech;
      const locked = combined(route, status.cloud?.smart);
      const tip = cleanupTip(route);
      return (
        <Setting
          row={
            <Row
              title={<Help label={control.label} tip={tip} />}
              caption={
                !locked && plan && api(plan.id)
                  ? "API cleanup is only available on this computer."
                  : undefined
              }
            >
              {locked && route ? (
                <Picker
                  disabled
                  label={control.label}
                  value={route}
                  options={[{ value: route, label: brand(route) }]}
                  onChange={() => {}}
                />
              ) : (
                <CleanupDropdown
                  status={status}
                  label={control.label}
                  onSigningIn={onSigningIn}
                />
              )}
            </Row>
          }
        >
          <CleanupRows
            locked={locked}
            route={route}
            provider={plan}
            model={status.cleanup?.model}
            change={change}
          />
        </Setting>
      );
    }
    case "dictation":
      return <DictationSettings status={status} label={control.label} />;
    case "toggle":
      return (
        <Row title={control.label}>
          <Switch
            checked={app.values[control.key] === true}
            aria-label={control.label}
            onChange={(on) => void changeApp(app, { [control.key]: on })}
          />
        </Row>
      );
    case "select":
      return (
        <Row title={control.label}>
          <Picker
            label={control.label}
            options={control.options}
            value={(app.values[control.key] as string | null) ?? null}
            onChange={(value) => void changeApp(app, { [control.key]: value })}
          />
        </Row>
      );
    case "text":
      return <TextControl app={app} control={control} />;
    case "model":
      return (
        <Row title={control.label}>
          <AppModelDropdown status={status} app={app} control={control} />
        </Row>
      );
  }
}

/** A line of text, saved when the owner leaves the field or presses
    Enter. */
function TextControl({
  app,
  control,
}: {
  app: App;
  control: Extract<Control, { kind: "text" }>;
}) {
  const saved = (app.values[control.key] as string | undefined) ?? "";
  const [draft, setDraft] = useState(saved);
  // A change from elsewhere shows, unless the owner is typing.
  useEffect(() => setDraft(saved), [saved]);
  const save = () => {
    if (draft !== saved) void changeApp(app, { [control.key]: draft });
  };
  return (
    <Row title={control.label}>
      <input
        aria-label={control.label}
        placeholder={control.placeholder}
        maxLength={control.max_length ?? 500}
        value={draft}
        onChange={(event) => setDraft(event.target.value)}
        onBlur={save}
        onKeyDown={(event) => {
          if (event.key === "Enter") save();
          if (event.key === "Escape") setDraft(saved);
        }}
        className={`${fieldChrome} block w-[220px] px-3 py-1.5 text-caption text-text-primary outline-none`}
      />
    </Row>
  );
}

/** The dictation settings the server keeps: the languages, the writing
    style, the cleanup instructions and Automatic styling. Each shows once
    the speech model or the cleanup in use has a choice for it. */
function DictationSettings({
  status,
  label,
}: {
  status: Status;
  label: string;
}) {
  const [instructions, setInstructions] = useState(false);
  const speech = status.models.find((model) => model.id === status.speech);
  const languages =
    (!status.cloud?.speech || status.cloud.speech === "local") &&
    speech &&
    speech.languages.length > 1;
  const locked = combined(status.cloud?.speech, status.cloud?.smart);
  const styled = locked
    ? status.cloud.speech === "codex"
    : followsStyle(status);
  const plan = !locked && cleanupPlan(status);
  return (
    <div role="group" aria-label={label}>
      <div className="pt-3 pb-1 text-eyebrow text-text-muted">{label}</div>
      {!languages && !styled && (
        <p className="m-0 pb-3 text-[13px] text-text-muted">
          Choose a speech model that knows more than one language, or a cleanup,
          to see these settings.
        </p>
      )}
      {languages && (
        <DictationLanguages status={status} offered={speech.languages} />
      )}
      {styled && (
        <Row sub title="Writing style">
          <Picker
            label="Writing style"
            options={STYLES.map(([value, label]) => ({ value, label }))}
            value={styleInUse(status)}
            onChange={(chosen) => change({ writing_style: chosen })}
          />
        </Row>
      )}
      {plan && (
        <Row sub title="Cleanup instructions">
          <Button size="row" onClick={() => setInstructions(true)}>
            Edit
          </Button>
        </Row>
      )}
      {styled && <AutomaticStyling status={status} />}
      {instructions && (
        <InstructionsWindow
          status={status}
          onClose={() => setInstructions(false)}
        />
      )}
    </div>
  );
}
