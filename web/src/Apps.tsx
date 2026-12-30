// Each app's section of the page, drawn from the controls the app declared
// (see `docs/apps.md`). An app sends data only: the page draws every
// control with its own parts, and shows the app's words as plain text.

import { useEffect, useState } from "react";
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
import { AutomaticStyling } from "./Styling";
import {
  change,
  changeApp,
  followsStyle,
  STYLES,
  styleInUse,
  type App,
  type Control,
  type Status,
} from "./server";

type AppRow =
  | Exclude<Control, { kind: "speech" | "cleanup" | "dictation" }>
  | {
      kind: "speech" | "cleanup" | "style" | "automatic" | "instructions";
      label: string;
    }
  | { kind: "languages"; label: string; offered: string[] };

/** Search and the page share the same rows, including model-dependent choices. */
export function appGroups(app: App, status: Status) {
  const transcription: AppRow[] = [];
  const cleanup: AppRow[] = [];
  const custom: AppRow[] = [];
  let dictation = false;
  for (const control of app.controls) {
    switch (control.kind) {
      case "speech":
        transcription.push({ kind: control.kind, label: control.label });
        break;
      case "cleanup":
        cleanup.push({ kind: control.kind, label: control.label });
        break;
      case "dictation":
        dictation = true;
        break;
      default:
        custom.push(control);
    }
  }
  if (dictation) {
    const route = status.cloud?.speech;
    const speech = status.models.find((model) => model.id === status.speech);
    if ((!route || route === "local") && speech && speech.languages.length > 1)
      transcription.push({
        kind: "languages",
        label: "Languages",
        offered: speech.languages,
      });
    const locked = combined(
      route,
      status.cloud?.smart,
      status.cloud?.openai_realtime,
    );
    if (
      locked ? route === "codex" || route === "openai_api" : followsStyle(status)
    ) {
      cleanup.push({ kind: "style", label: "Writing style" });
      cleanup.push({ kind: "automatic", label: "Automatic styling" });
    }
    if (!locked && cleanupPlan(status))
      cleanup.push({ kind: "instructions", label: "Cleanup instructions" });
  }
  return [
    { title: "Transcription", rows: transcription },
    { title: "AI Text Cleanup", rows: cleanup },
    { title: undefined, rows: custom },
  ].filter(({ rows }) => rows.length);
}

export function Apps({
  app,
  status,
  onSigningIn,
}: {
  app: App;
  status: Status;
  onSigningIn: (signingIn: SigningIn) => void;
}) {
  const groups = appGroups(app, status);
  if (!groups.length)
    return (
      <p className="text-caption text-text-muted">
        No settings are available for {app.name} yet.
      </p>
    );
  return groups.map(({ title, rows }) => (
    <Group key={title ?? "custom"} title={title}>
      {rows.map((control) => (
        <AppControl
          key={"key" in control ? control.key : control.kind}
          status={status}
          app={app}
          control={control}
          onSigningIn={onSigningIn}
        />
      ))}
    </Group>
  ));
}

function AppControl({
  status,
  app,
  control,
  onSigningIn,
}: {
  status: Status;
  app: App;
  control: AppRow;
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
      const locked = combined(
        route,
        status.cloud?.smart,
        status.cloud?.openai_realtime,
      );
      const tip = cleanupTip(route, status.cloud?.openai_realtime);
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
    case "languages":
      return <DictationLanguages status={status} offered={control.offered} />;
    case "style":
      return (
        <Row title={control.label}>
          <Picker
            label={control.label}
            options={STYLES.map(([value, label]) => ({ value, label }))}
            value={styleInUse(status)}
            onChange={(chosen) => change({ writing_style: chosen })}
          />
        </Row>
      );
    case "automatic":
      return <AutomaticStyling status={status} />;
    case "instructions":
      return <Instructions status={status} />;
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
        className={`${fieldChrome} block h-[34px] w-[172px] px-3 py-1.5 text-caption text-text-primary outline-none`}
      />
    </Row>
  );
}

function Instructions({ status }: { status: Status }) {
  const [open, setOpen] = useState(false);
  return (
    <Row title="Cleanup instructions">
      <Button size="row" onClick={() => setOpen(true)}>
        Edit
      </Button>
      {open && (
        <InstructionsWindow status={status} onClose={() => setOpen(false)} />
      )}
    </Row>
  );
}
