import { useEffect, useState, type ReactNode } from "react";
import { toast } from "@ui-sdk/react/toast";
import { ChevronRightIcon, PlusIcon } from "@/components/icons/sf";
import { Button } from "@/components/shadcn/button";
import { DeviceRow, Group, Row } from "@/components/shared/SettingsRows";
import { AddDeviceWindow } from "./AddDeviceWindow";
import { Apps } from "./Apps";
import { Logo } from "./Logo";
import { CodeSignIn, ModelLibrary, type SigningIn } from "./Models";
import { ComputerIcon, Eyebrow, PhoneIcon } from "./parts";
import {
  api,
  run,
  useServer,
  type Connection,
  type Device,
  type Status,
} from "./server";

/** ServeMate's settings page: the shared models, each app's section,
    the other devices, and how programs reach the server. */
export function App() {
  const { status, running } = useServer();
  const [adding, setAdding] = useState(false);
  // A sign-in that waits for the code its page shows.
  const [signingIn, setSigningIn] = useState<SigningIn | null>(null);
  // Claude Code can finish by itself, in the browser: then nothing waits.
  const signedIn =
    !!signingIn &&
    !!status?.text.find((one) => one.id === signingIn.provider.id)?.ready;
  useEffect(() => {
    if (signedIn) setSigningIn(null);
  }, [signedIn]);

  return (
    <main className="mx-auto max-w-[620px] rounded-xl border border-border bg-surface px-[18px] pt-4 pb-[18px] shadow-soft">
      <header className="mb-5 flex items-center justify-between gap-3">
        <Logo />
        <span
          role="status"
          className="flex items-center gap-2 text-[13px] text-text-muted"
        >
          <i
            className={`h-2 w-2 rounded-full ${running ? "bg-success" : "bg-text-whisper"}`}
          />
          {running && status ? `Running on ${status.computer}` : "Not running"}
        </span>
      </header>

      {status && (
        <>
          <Eyebrow>AI models</Eyebrow>
          <ModelLibrary status={status} onSigningIn={setSigningIn} />

          <Apps status={status} onSigningIn={setSigningIn} />

          <Eyebrow>Other devices</Eyebrow>
          <Devices status={status} onAdd={() => setAdding(true)} />

          <Eyebrow>Advanced</Eyebrow>
          <Advanced />

          {adding && (
            <AddDeviceWindow status={status} onClose={() => setAdding(false)} />
          )}
          {signingIn && (
            <CodeSignIn
              signingIn={signingIn}
              onClose={() => setSigningIn(null)}
            />
          )}
        </>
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
    <Group>
      {/* Under the "Other devices" heading: the row says what it does. */}
      <Row title="Add a device">
        {devices.length ? (
          <Button size="row" aria-label="Add a device" onClick={onAdd}>
            <PlusIcon size={14} />
            Add
          </Button>
        ) : (
          <Button size="row" aria-label="Set up a device" onClick={onAdd}>
            Set up
          </Button>
        )}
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
            onClick={() => run(() => api("DELETE", `/v1/devices/${device.id}`))}
          >
            Disconnect
          </Button>
        </DeviceRow>
      ))}
    </Group>
  );
}

/** How the owner's own programs reach the server. */
function Advanced() {
  const [open, setOpen] = useState(false);
  const [keyShown, setKeyShown] = useState(false);
  const [connection, setConnection] = useState<Connection | null>(null);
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
    <div className="flex min-h-12 items-center gap-2.5 py-1.5">
      <span className="me-auto text-body-sm font-medium">{title}</span>
      <span className="min-w-0 truncate text-[13px] text-text-muted">
        {value}
      </span>
      {more}
      {copied && (
        <Button aria-label={`Copy ${title}`} onClick={() => copy(copied)}>
          Copy
        </Button>
      )}
    </div>
  );
  const agents = `${location.origin}/mcp`;
  return (
    <Group>
      <Button
        variant="link"
        size="inline"
        aria-expanded={open}
        className="min-h-12 w-full justify-between px-0 text-body-sm font-medium text-text-primary"
        onClick={async () => {
          setOpen(!open);
          // Where the server answers may have changed since the page opened.
          if (!open)
            setConnection(
              (await run(() => api<Connection>("GET", "/v1/connection"))) ??
                connection,
            );
        }}
      >
        Server Key, address and agents
        <ChevronRightIcon
          className={`text-text-muted transition-transform duration-150 ${open ? "rotate-90" : ""}`}
        />
      </Button>
      {open && connection && (
        <>
          {/* The key is the owner's to copy, not an agent's to read. */}
          <div data-agent-hidden>
            {line(
              "Server Key",
              keyShown ? connection.key : "••••••••••••",
              connection.key,
              <Button onClick={() => setKeyShown(!keyShown)}>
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
        </>
      )}
    </Group>
  );
}
