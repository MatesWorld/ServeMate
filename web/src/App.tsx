import { useEffect, useRef, useState, type ReactNode } from "react";
import { toast } from "@ui-sdk/react/toast";
import { PlusIcon } from "@/components/icons/sf";
import { Button } from "@/components/shadcn/button";
import { DeviceRow, Group, Row } from "@/components/shared/SettingsRows";
import { AddDeviceWindow } from "./AddDeviceWindow";
import { Apps } from "./Apps";
import { Sidebar, revealSettingRow, categories } from "./Sidebar";
import { CodeSignIn, ModelLibrary, type SigningIn } from "./Models";
import { ComputerIcon, PhoneIcon } from "./parts";
import {
  api,
  run,
  useServer,
  type Connection,
  type Device,
  type Status,
} from "./server";

export function App() {
  const { status } = useServer();
  if (!status)
    return (
      <p role="status" className="text-caption text-text-muted">
        Connecting…
      </p>
    );
  return <Settings status={status} />;
}

function Settings({ status }: { status: Status }) {
  const [selection, setSelection] = useState<string>();
  const content = useRef<HTMLDivElement>(null);
  const sections = categories(status);
  const active =
    sections.find((section) => section.id === selection) ?? sections[0];
  const app = active.app;
  const [adding, setAdding] = useState(false);
  // A sign-in that waits for the code its page shows.
  const [signingIn, setSigningIn] = useState<SigningIn | null>(null);
  // Claude Code can finish by itself, in the browser: then nothing waits.
  const signedIn =
    !!signingIn &&
    !!status.text.find((one) => one.id === signingIn.provider.id)?.ready;
  useEffect(() => {
    if (signedIn) setSigningIn(null);
  }, [signedIn]);

  return (
    <main className="flex h-[min(620px,100dvh)] w-[min(880px,100vw)] overflow-hidden rounded-xl bg-surface shadow-dialog max-sm:h-dvh max-sm:flex-col max-sm:rounded-none">
      <Sidebar
        sections={sections}
        status={status}
        active={active}
        onPick={(section, row) => {
          setSelection(section.id);
          if (row)
            requestAnimationFrame(() => revealSettingRow(content.current, row));
        }}
      />
      <section
        className="flex min-h-0 min-w-0 flex-1 flex-col"
        aria-labelledby="category"
      >
        <h2
          id="category"
          className="shrink-0 truncate px-10 pt-7 pb-5 text-heading-2 max-md:px-4 max-sm:py-3"
        >
          {active.label}
        </h2>
        <div
          ref={content}
          key={active.id}
          className="min-h-0 flex-1 space-y-5 overflow-y-auto px-10 pb-6 max-md:px-4"
        >
          {app && <Apps app={app} status={status} onSigningIn={setSigningIn} />}
          {active.id === "devices" && (
            <Devices status={status} onAdd={() => setAdding(true)} />
          )}
          {active.id === "models" && (
            <ModelLibrary status={status} onSigningIn={setSigningIn} />
          )}
          {active.id === "advanced" && <Advanced />}
        </div>
      </section>
      {adding && (
        <AddDeviceWindow status={status} onClose={() => setAdding(false)} />
      )}
      {signingIn && (
        <CodeSignIn signingIn={signingIn} onClose={() => setSigningIn(null)} />
      )}
    </main>
  );
}

/** "Active now", or how long ago the device last used the models. */
function lastActive(device: Device) {
  const minutes = Math.floor((Date.now() / 1000 - device.active) / 60);
  if (minutes < 2) return "Active now";
  const [amount, unit] =
    minutes < 60
      ? ([minutes, "minute"] as const)
      : minutes < 60 * 24
        ? ([Math.floor(minutes / 60), "hour"] as const)
        : ([Math.floor(minutes / (60 * 24)), "day"] as const);
  const time = new Intl.RelativeTimeFormat("en", { style: "narrow" }).format(
    -amount,
    unit,
  );
  return `Active ${time}`;
}

function Devices({ status, onAdd }: { status: Status; onAdd: () => void }) {
  // "Active 2m ago" moves on its own.
  const [, tick] = useState(0);
  useEffect(() => {
    const ticking = setInterval(() => tick((count) => count + 1), 30_000);
    return () => clearInterval(ticking);
  }, []);
  const devices = status.devices;
  return (
    <>
      {!status.apps.length && (
        <p className="text-caption text-text-secondary">
          No app has connected yet. Each app that uses this server shows its
          settings here.
        </p>
      )}
      <Group title="Connected devices">
        <Row
          title={`${devices.length} ${devices.length === 1 ? "device" : "devices"}`}
        >
          <Button size="row" aria-label="Add a device" onClick={onAdd}>
            <PlusIcon size={14} />
            Add
          </Button>
        </Row>
        {devices.map((device) => (
          <DeviceRow
            key={device.id}
            icon={device.kind === "phone" ? <PhoneIcon /> : <ComputerIcon />}
            name={device.name}
            about={[device.system, lastActive(device)]
              .filter(Boolean)
              .join(" · ")}
          >
            <Button
              size="row"
              aria-label={`Disconnect ${device.name}`}
              data-agent-confirm={`Disconnects ${device.name} from this server`}
              onClick={() =>
                run(() => api("DELETE", `/v1/devices/${device.id}`))
              }
            >
              Disconnect
            </Button>
          </DeviceRow>
        ))}
      </Group>
    </>
  );
}

/** How the owner's own programs reach the server. */
function Advanced() {
  const [keyShown, setKeyShown] = useState(false);
  const [connection, setConnection] = useState<Connection | null>();
  const load = async () => {
    setConnection(undefined);
    setConnection(
      (await run(() => api<Connection>("GET", "/v1/connection"))) ?? null,
    );
  };
  useEffect(() => {
    void load();
  }, []);
  if (connection === undefined)
    return (
      <p role="status" className="text-caption">
        Loading…
      </p>
    );
  if (!connection) return <Button onClick={load}>Try again</Button>;

  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast.success("Copied");
    } catch {
      toast.error("Couldn’t copy");
    }
  };
  const line = (
    title: string,
    value: string,
    copied?: string | null,
    more?: ReactNode,
  ) => (
    <div
      data-setting-row
      className="flex min-h-11 flex-wrap items-center gap-x-5 gap-y-1 py-1.5"
    >
      <h4 className="me-auto text-caption">{title}</h4>
      <span className="min-w-0 flex-1 text-end text-supporting text-text-secondary [overflow-wrap:anywhere] max-md:order-last max-md:basis-full max-md:text-start">
        {value}
      </span>
      <div className="flex gap-2">
        {more}
        {copied && (
          <Button
            className="w-[82px]"
            aria-label={`Copy ${title}`}
            onClick={() => copy(copied)}
          >
            Copy
          </Button>
        )}
      </div>
    </div>
  );
  const agents = `${location.origin}/mcp`;
  return (
    <Group title="Connection">
      <div data-agent-hidden>
        {line(
          "Server Key",
          keyShown ? connection.key : "••••••••••••",
          connection.key,
          <Button className="w-[82px]" onClick={() => setKeyShown(!keyShown)}>
            {keyShown ? "Hide" : "Show"}
          </Button>,
        )}
      </div>
      {line(
        "Address for other devices",
        connection.address ?? "Not on a network",
        connection.address,
      )}
      {line("Address for AI agents", agents, agents)}
    </Group>
  );
}
