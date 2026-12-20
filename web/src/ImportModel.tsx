import { useEffect, useRef, useState } from "react";
import { toast } from "@ui-sdk/react/toast";
import { PlusIcon } from "@/components/icons/sf";
import { Button } from "@/components/shadcn/button";
import {
  FieldLabel,
  fieldChrome,
  PrimaryButton,
  SecondaryButton,
} from "@/components/shared/dialogChrome";
import { Row } from "@/components/shared/SettingsRows";
import { Segmented, Window } from "./parts";
import { api, type Connection } from "./server";

type Result = { files: string[] } | { name: string; kind: "speech" | "text" };

async function importModel(
  body: FormData | string,
  signal: AbortSignal,
): Promise<Result> {
  // Use the local owner's key for this request only. A File is streamed by
  // the browser to this server. Neither the file nor its path goes to the Hub.
  const { key } = await api<Connection>("GET", "/v1/connection");
  const headers = new Headers({ Authorization: "Bearer " + key });
  const local = body instanceof FormData;
  if (!local) headers.set("Content-Type", "application/json");
  const response = await fetch(local ? "/v1/import/file" : "/v1/import", {
    method: "POST",
    headers,
    body,
    signal,
    redirect: "error",
  });
  if (!response.ok) {
    const failure = await response.json().catch(() => null);
    throw new Error(failure?.error?.message ?? "Could not import this model.");
  }
  return response.json();
}

export function ImportModel() {
  const [open, setOpen] = useState(false);
  return (
    <Row title="Custom models">
      <Button size="row" onClick={() => setOpen(true)}>
        <PlusIcon size={14} /> Add a model
      </Button>
      {open && <ImportWindow onClose={() => setOpen(false)} />}
    </Row>
  );
}

function ImportWindow({ onClose }: { onClose: () => void }) {
  const [source, setSource] = useState("hub");
  const [repository, setRepository] = useState("");
  const [token, setToken] = useState("");
  const [choices, setChoices] = useState<string[]>([]);
  const [choice, setChoice] = useState("");
  const [file, setFile] = useState<File>();
  const [instructions, setInstructions] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const pending = useRef<AbortController | null>(null);
  const picker = useRef<HTMLInputElement>(null);
  const local = source === "local";
  const ready = local
    ? !!file
    : !!repository.trim() && (!choices.length || !!choice);
  const field =
    fieldChrome + " block w-full px-3 py-2 text-caption text-text-primary";
  useEffect(() => () => pending.current?.abort(), []);

  function resetChoice() {
    setChoices([]);
    setChoice("");
    setError("");
  }

  async function add() {
    if (!ready || pending.current) return;
    const controller = new AbortController();
    pending.current = controller;
    setError("");
    setBusy(true);
    try {
      let body: FormData | string;
      if (local && file) {
        body = new FormData();
        body.append("instructions", instructions.trim());
        body.append("model", file);
      } else {
        body = JSON.stringify({
          repository: repository.trim(),
          token: token.trim() || null,
          file: choice || null,
          instructions: instructions.trim(),
        });
      }
      const result = await importModel(body, controller.signal);
      if ("files" in result) {
        setChoices(result.files);
        return;
      }
      toast.success(
        `Added ${result.name} to ${result.kind === "speech" ? "Speech" : "Text"}`,
      );
      onClose();
    } catch (e) {
      if (!controller.signal.aborted)
        setError(
          e instanceof Error ? e.message : "Could not import this model.",
        );
    } finally {
      pending.current = null;
      setBusy(false);
    }
  }

  return (
    <Window title="Add a model" width={480} onClose={onClose}>
      <fieldset
        className="flex min-h-0 min-w-0 flex-col gap-4 overflow-y-auto p-1"
        disabled={busy}
      >
        <Segmented
          label="Model source"
          value={source}
          options={[
            { value: "hub", label: "Hugging Face" },
            { value: "local", label: "Local file" },
          ]}
          onChange={(value) => {
            setSource(value);
            setToken("");
            resetChoice();
          }}
        />
        {local ? (
          <div className="flex items-center gap-3">
            <input
              type="file"
              hidden
              ref={picker}
              accept=".gguf"
              onChange={(event) => {
                setFile(event.target.files?.[0]);
                setError("");
              }}
            />
            <Button onClick={() => picker.current?.click()}>
              Choose GGUF file
            </Button>
            <span className="truncate text-caption text-text-secondary">
              {file?.name}
            </span>
          </div>
        ) : (
          <>
            <div className="space-y-1">
              <FieldLabel htmlFor="hub-repository">
                Repository link or owner/name
              </FieldLabel>
              <input
                id="hub-repository"
                autoComplete="off"
                spellCheck={false}
                className={field}
                value={repository}
                onChange={(event) => {
                  setRepository(event.target.value);
                  resetChoice();
                }}
              />
            </div>
            <div className="space-y-1" data-agent-hidden>
              <FieldLabel htmlFor="hub-token">
                Read token for a private repository
              </FieldLabel>
              <input
                id="hub-token"
                type="password"
                autoComplete="off"
                className={field}
                value={token}
                onChange={(event) => {
                  setToken(event.target.value);
                  resetChoice();
                }}
              />
            </div>
            {choices.length > 0 && (
              <div className="space-y-1">
                <FieldLabel htmlFor="hub-file">GGUF file</FieldLabel>
                <select
                  id="hub-file"
                  className={field}
                  value={choice}
                  onChange={(event) => setChoice(event.target.value)}
                >
                  <option value="" disabled>
                    Choose a file
                  </option>
                  {choices.map((path) => (
                    <option key={path} value={path}>
                      {path}
                    </option>
                  ))}
                </select>
              </div>
            )}
          </>
        )}
        <div className="space-y-1">
          <FieldLabel htmlFor="model-instructions">
            Cleanup instructions (optional)
          </FieldLabel>
          <textarea
            id="model-instructions"
            className={field}
            rows={3}
            value={instructions}
            onChange={(event) => setInstructions(event.target.value)}
          />
        </div>
        {error && (
          <p role="alert" className="text-supporting text-error">
            {error}
          </p>
        )}
      </fieldset>
      <div className="flex justify-end gap-2">
        <SecondaryButton onClick={onClose}>Cancel</SecondaryButton>
        <PrimaryButton disabled={busy || !ready} onClick={() => void add()}>
          {busy ? "Importing…" : "Add model"}
        </PrimaryButton>
      </div>
    </Window>
  );
}
