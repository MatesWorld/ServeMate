import { useEffect, useId, useState, useRef } from "react";
import { ToggleGroup, ToggleGroupItem } from "@/components/shadcn/toggle-group";
import { Button } from "@/components/shadcn/button";
import { InfoTooltip } from "@/components/ui/Tooltip";
import { ModalFrame } from "@/components/ui/ModalFrame";
import { fieldChrome, ModalTitle } from "./dialogChrome";
import { Row, Picker } from "./SettingsRows";
import { CONTROL_WIDTH } from "./ModelDropdown";

const words: Record<string, string> = {
  accounts: "Your AI accounts",
  model: "Model",
  speechModel: "Speech model",
  cleanupModel: "Cleanup model",
  effort: "Effort",
  geminiTiming:
    "Live shows words as you speak for up to 10 minutes. For longer recordings, choose Gemini Transcribe 1 to transcribe after recording.",
  timing:
    "Live models show words as you speak. Other models transcribe after recording.",
  transcription: "Transcription",
  smartTip:
    "Verbatim keeps your wording and lets you choose Cleanup. Smart cleans up the text for you.",
  verbatim: "Verbatim",
  smart: "Smart",
  delay: "Live text delay",
  delayTip: "Lower shows words sooner. Higher can improve accuracy.",
  off: "Off",
  minimal: "Minimal",
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max",
  ultra: "Ultra",
  persistent: "Persistent",
  cost: "Fast uses more API credits.",
  credits: "Fast uses Claude usage credits.",
  refused: "Claude did not allow Fast on this account.",
  unavailable: "Fast needs Claude usage credits.",
  speed: "Speed",
  normal: "Normal",
  fast: "Fast",
  stored: "Stored key",
  replace: "Replace",
  enter: "Enter API key",
  key: "API key",
  billing:
    "API use is billed separately. Charges may apply when credits run out.",
  confirmRemove:
    "Remove this key from this computer? This affects Speech and Cleanup.",
  remove: "Remove",
  cancel: "Cancel",
  save: "Save",
  locked: "GPT-6.3 Astra transcribes and cleans up together at Low effort.",
  realtimeLocked:
    "GPT-Realtime-2.1 transcribes and cleans up together at Low effort.",
  gem: "Antigravity transcribes and cleans up together.",
};
export const cleanupTip = (route?: string | null, realtime = false) =>
  route === "codex"
    ? words.locked
    : route === "openai_api" && realtime
      ? words.realtimeLocked
      : route === "antigravity"
        ? words.gem
        : undefined;

function useWords() {
  return (word: string) => words[word] ?? word;
}

type Provider = {
  kind: "chat" | "completion";
  id: string;
  name: string;
  ready: boolean;
  dictation_model?: string | null;
  models?: { id: string; name: string; fast?: boolean; efforts?: string[] }[];
  default_model?: string | null;
  effort?: string | null;
  fast?: boolean;
  fast_allowed?: boolean;
  fast_refused?: boolean;
};
type Cloud = {
  openai_batch: boolean;
  openai_realtime?: boolean;
  gemini_batch: boolean;
  smart: boolean;
  delay: string;
};
type Change = (change: {
  cloud?: Partial<Cloud> & {
    provider?: string;
    model?: string;
    effort?: string;
    fast?: boolean;
  };
  cleanup_model?: string;
  claude_fast?: boolean;
  [key: string]: unknown;
}) => void;
const names: Record<string, string> = {
  chatgpt: "ChatGPT",
  codex: "ChatGPT",
  openai_api: "ChatGPT",
  claude_code: "Claude",
  claude_api: "Claude",
  antigravity: "Gemini",
  gemini_api: "Gemini",
};
const methods: Record<string, string> = {
  chatgpt: "Regular",
  codex: "Codex",
  claude_code: "Claude Code",
  antigravity: "Antigravity",
};
export const method = (id: string) =>
  methods[id] ?? (api(id) ? "API key" : brand(id));
export const brand = (id: string) => names[id] ?? id;
export const api = (id: string) => id.endsWith("_api");
export const combined = (
  route?: string | null,
  smart = false,
  realtime = false,
) =>
  route === "codex" ||
  route === "antigravity" ||
  (route === "gemini_api" && smart) ||
  (route === "openai_api" && realtime);
export const available = (p: Provider, speech: boolean) =>
  p.ready && (!speech || api(p.id) || !!p.dictation_model);
const groups = [
  ["chatgpt", "codex", "openai_api"],
  ["claude_code", "claude_api"],
  ["antigravity", "gemini_api"],
];
export function useRoutes<P extends Provider>(
  providers: P[],
  speech: boolean,
  active: string | null | undefined,
  choose: (id: string) => void,
) {
  const [browsing, setBrowsing] = useState<Record<string, string>>({});
  useEffect(() => setBrowsing({}), [active]);
  const extra = speech
    ? []
    : providers
        .filter((p) => !names[p.id] && p.kind === "chat")
        .map((p) => [p.id]);
  return [...groups, ...extra]
    .map((ids) => {
      const routes = ids.flatMap((id) =>
        providers.filter(
          (p) =>
            p.id === id &&
            (!speech ||
              ["codex", "openai_api", "antigravity", "gemini_api"].includes(
                id,
              )),
        ),
      );
      const name = names[ids[0]] ?? routes[0]?.name ?? ids[0];
      const provider =
        routes.find((p) => p.id === browsing[name]) ??
        routes.find((p) => p.id === active) ??
        // A stored key alone never opts a user into API billing.
        routes.find((p) => !api(p.id) && available(p, speech)) ??
        routes[0];
      const select = (id: string) => {
        setBrowsing({ ...browsing, [name]: id });
        if (routes.some((p) => p.id === id && available(p, speech))) choose(id);
      };
      return {
        name,
        provider,
        routes,
        select,
        switcher: routes.length > 1 && (
          <Segments
            label={name}
            value={provider.id}
            options={routes.map((p) => [p.id, methods[p.id] ?? "API"])}
            change={select}
          />
        ),
        id: routes[0]?.id,
        selected: routes.some((p) => p.id === active),
      };
    })
    .filter((g) => g.provider);
}

function Segments({
  label,
  options,
  value,
  change,
  disabled,
}: {
  label: string;
  options: [string, string][];
  value: string;
  change: (id: string) => void;
  disabled?: string;
}) {
  return (
    <ToggleGroup
      width="fill"
      className="w-full"
      aria-label={label}
      value={[value]}
      deselectable={false}
      onValueChange={(next) => {
        if (next[0] && next[0] !== value) change(next[0]);
      }}
    >
      {options.map(([id, label]) => (
        <ToggleGroupItem
          className="min-w-0 px-1 text-xs"
          key={id}
          value={id}
          disabled={disabled === id}
        >
          {label}
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  );
}

export function Help({ label, tip }: { label: string; tip?: string }) {
  return (
    <span className="inline-flex items-center gap-1">
      {label}
      {tip && <InfoTooltip>{tip}</InfoTooltip>}
    </span>
  );
}
function fixed(label: string, value: string) {
  return (
    <Row sub title={label}>
      <Picker
        disabled
        label={label}
        value={value}
        options={[{ value, label: value }]}
        onChange={() => {}}
      />
    </Row>
  );
}
const delayValues = ["minimal", "low", "medium", "high", "xhigh"];
const astra = "GPT-6.3 Astra";
const realtimeModel = "GPT-Realtime-2.1";
export function SpeechRows({
  route,
  cloud,
  change,
  provider,
}: {
  route?: string | null;
  cloud?: Cloud | null;
  change: Change;
  provider?: Provider;
}) {
  const t = useWords();
  if (!route || route === "local") return null;
  if (route === "codex") return fixed(t("model"), astra);
  if (route === "antigravity")
    return fixed(
      t("model"),
      provider?.models?.find((m) => m.id === provider.dictation_model)?.name ??
        "Gemini 4 Neon",
    );
  if (!cloud) return null;
  const g = route === "gemini_api";
  const options = g
    ? [
        { value: "0", label: "Gemini Transcribe Live 1" },
        { value: "1", label: "Gemini Transcribe 1" },
      ]
    : [
        { value: "live", label: "GPT-Live-Transcribe" },
        { value: "batch", label: "GPT-Transcribe" },
        { value: "realtime", label: realtimeModel },
      ];
  const value = g
    ? cloud.gemini_batch
      ? "1"
      : "0"
    : cloud.openai_realtime
      ? "realtime"
      : cloud.openai_batch
        ? "batch"
        : "live";
  return (
    <>
      <Row
        sub
        title={
          <Help label={t("model")} tip={t(g ? "geminiTiming" : "timing")} />
        }
      >
        <Picker
          label={t("speechModel")}
          value={value}
          options={options}
          onChange={(v) =>
            change({
              cloud: g
                ? { gemini_batch: v === "1" }
                : {
                    openai_batch: v === "batch",
                    openai_realtime: v === "realtime",
                  },
            })
          }
        />
      </Row>
      {g ? (
        <Row
          sub
          title={<Help label={t("transcription")} tip={t("smartTip")} />}
        >
          <div style={{ width: CONTROL_WIDTH }}>
            <Segments
              label={t("transcription")}
              value={cloud.smart ? "smart" : "verbatim"}
              options={[
                ["verbatim", t("verbatim")],
                ["smart", t("smart")],
              ]}
              change={(v) => change({ cloud: { smart: v === "smart" } })}
            />
          </div>
        </Row>
      ) : (
        !cloud.openai_batch &&
        !cloud.openai_realtime && (
          <Row sub title={<Help label={t("delay")} tip={t("delayTip")} />}>
            <Picker
              label={t("delay")}
              options={delayValues.map((value) => ({ value, label: t(value) }))}
              value={cloud.delay || "low"}
              onChange={(delay) => change({ cloud: { delay } })}
            />
          </Row>
        )
      )}
    </>
  );
}

export function CleanupRows({
  locked,
  route,
  provider: p,
  model,
  change,
}: {
  locked: boolean;
  route?: string | null;
  provider?: Provider;
  model?: string | null;
  change: Change;
}) {
  const t = useWords();
  if (locked)
    return route === "codex" || route === "openai_api" ? (
      <>
        {fixed(t("model"), route === "openai_api" ? realtimeModel : astra)}
        {fixed(t("effort"), t("low"))}
      </>
    ) : null;
  if (!p || (!p.ready && !api(p.id)) || !p.models?.length || p.id === "local")
    return null;
  const selected = model ?? p.default_model ?? null;
  const info = p.models.find((m) => m.id === selected);
  const cloud = api(p.id) || p.id === "codex";
  const prefix = p.id === "claude_code" ? "claude" : p.id;
  const efforts = info?.efforts?.length
    ? info.efforts
    : ["low", "medium", "high", "xhigh", "max"];
  return (
    <>
      <Row sub title={t("model")}>
        <Picker
          label={t("cleanupModel")}
          value={selected}
          options={p.models.map(({ id, name }) => ({ value: id, label: name }))}
          onChange={(id) =>
            change(
              cloud
                ? { cloud: { provider: p.id, model: id }, cleanup_model: "" }
                : { [prefix + "_model"]: id, cleanup_model: "" },
            )
          }
        />
      </Row>
      {p.effort && (
        <Row sub title={t("effort")}>
          <Picker
            label={t("effort")}
            value={p.effort}
            options={efforts.map((value) => ({ value, label: t(value) }))}
            onChange={(effort) =>
              change(
                cloud
                  ? { cloud: { provider: p.id, effort } }
                  : { [prefix + "_effort"]: effort },
              )
            }
          />
        </Row>
      )}
    </>
  );
}

export function Fast({
  provider: p,
  model,
  change,
}: {
  provider: Provider;
  model?: string | null;
  change: Change;
}) {
  const t = useWords();
  if (
    !p.ready ||
    !p.models?.find((m) => m.id === (model ?? p.default_model))?.fast
  )
    return null;
  const tip = api(p.id)
    ? "cost"
    : p.id === "codex"
      ? null
      : p.fast_allowed
        ? "credits"
        : p.fast_refused
          ? "refused"
          : "unavailable";
  return (
    <div className="mt-2 flex items-center gap-1 border-t border-border pt-2 text-xs">
      {tip && <InfoTooltip>{t(tip)}</InfoTooltip>}
      <div className="min-w-0 grow">
        <Segments
          label={t("speed")}
          value={p.fast && p.fast_allowed ? "fast" : "normal"}
          disabled={p.fast_allowed ? undefined : "fast"}
          options={[
            ["normal", t("normal")],
            ["fast", t("fast")],
          ]}
          change={(id) =>
            change(
              p.id === "claude_code"
                ? { claude_fast: id === "fast" }
                : {
                    cloud: {
                      provider: p.id,
                      model: model ?? p.default_model ?? undefined,
                      fast: id === "fast",
                    },
                  },
            )
          }
        />
      </div>
    </div>
  );
}

export function KeyField({
  provider: p,
  open,
}: {
  provider: Provider;
  open: () => void;
}) {
  const t = useWords();
  return (
    <button
      type="button"
      onClick={open}
      className="mt-2 flex h-8 w-full items-center gap-1.5 rounded-md border border-border bg-surface-field px-2 text-xs text-text-muted hover:border-accent"
    >
      <svg
        width="14"
        height="14"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        aria-hidden="true"
      >
        <path d="M14 13a6 6 0 1 0-3-3l-8 8v4h4v-3h3v-2z" />
        <circle cx="17" cy="7" r="1" />
      </svg>
      {p.ready ? t("stored") : t("enter")}
      {p.ready && <span className="ms-auto text-accent">{t("replace")}</span>}
    </button>
  );
}

export function KeyDialog({
  provider: p,
  close,
  save,
}: {
  provider: Provider;
  close: () => void;
  save: (key: string | null) => Promise<boolean>;
}) {
  const t = useWords();
  const title = useId();
  const ref = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);
  const [removing, setRemoving] = useState(false);
  const submit = async (key: string | null) => {
    if (busy) return;
    setBusy(true);
    try {
      if (await save(key)) close();
    } finally {
      setBusy(false);
    }
  };
  return (
    <ModalFrame
      labelledBy={title}
      width={376}
      initialFocusRef={ref}
      onDismiss={close}
      dismissible={!busy}
    >
      <ModalTitle id={title}>
        {p.id === "openai_api" ? "OpenAI" : brand(p.id)} {t("key")}
      </ModalTitle>
      <form
        className="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          void submit(removing ? null : ref.current!.value.trim());
        }}
      >
        <p className="text-caption text-text-muted">
          {t(removing ? "confirmRemove" : "billing")}
        </p>
        {!removing && (
          <input
            ref={ref}
            type="password"
            autoComplete="off"
            required
            minLength={8}
            maxLength={2048}
            aria-label={t("key")}
            placeholder={t("enter")}
            className={fieldChrome}
          />
        )}
        <div className="flex items-center justify-end gap-2">
          {p.ready && !removing && (
            <Button
              type="button"
              variant="ghost"
              className="me-auto text-error"
              disabled={busy}
              onClick={() => setRemoving(true)}
            >
              {t("remove")}
            </Button>
          )}
          <Button
            type="button"
            variant="secondary"
            disabled={busy}
            onClick={close}
          >
            {t("cancel")}
          </Button>
          <Button type="submit" disabled={busy}>
            {t(removing ? "remove" : "save")}
          </Button>
        </div>
      </form>
    </ModalFrame>
  );
}
