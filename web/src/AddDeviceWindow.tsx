import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "@ui-sdk/react/toast";
import { Button } from "@/components/shadcn/button";
import { ServerMark } from "./Logo";
import { ComputerIcon, PhoneIcon, ScanIcon, Segmented, Window } from "./parts";
import { api, run, type PairingCode, type Status } from "./server";

/** A live pairing code: its digits, the time it runs out, and its link as a
    QR picture. */
type Code = { digits: string; expires: number; picture?: string };

const clock = (seconds: number) =>
  `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;

/**
 * The Connect a device window: one live pairing code with its countdown, as
 * a QR code for a phone and as six digits for a computer. It closes once the
 * device is added.
 */
export function AddDeviceWindow({
  status,
  onClose,
}: {
  status: Status;
  onClose: () => void;
}) {
  const [kind, setKind] = useState<"phone" | "computer">("phone");
  const [code, setCode] = useState<Code | null>(null);
  const [, tick] = useState(0);
  const devicesBefore = useRef(status.devices.length);
  const added = status.devices.length > devicesBefore.current;
  const latest = useRef({ added, onClose, devices: status.devices });
  latest.current = { added, onClose, devices: status.devices };

  /** Makes a new pairing code, which replaces the one before. */
  const makeCode = useCallback(async () => {
    const made = await run(() => api<PairingCode>("POST", "/v1/pairing-code"));
    if (!made) return;
    // The digits show at once; the picture follows.
    const next: Code = {
      digits: made.code,
      expires: Date.now() + made.expires_in * 1000,
    };
    setCode(next);
    const picture = await run(() =>
      api<string>("POST", "/v1/qr", { text: made.link }),
    );
    setCode((now) =>
      now !== next
        ? now
        : picture
          ? {
              ...next,
              picture: URL.createObjectURL(
                new Blob([picture], { type: "image/svg+xml" }),
              ),
            }
          : // Without its picture the code is of no use to a phone.
            { ...next, expires: 0 },
    );
  }, []);

  useEffect(() => {
    void makeCode();
    // The countdown moves on its own.
    const ticking = setInterval(() => tick((count) => count + 1), 500);
    return () => {
      clearInterval(ticking);
      // A code that added no device is cancelled with its window.
      if (!latest.current.added)
        api("DELETE", "/v1/pairing-code").catch(() => {});
    };
  }, [makeCode]);
  useEffect(
    () => () => {
      if (code?.picture) URL.revokeObjectURL(code.picture);
    },
    [code?.picture],
  );
  // The device the code was for is added: the window is done.
  useEffect(() => {
    if (!added) return;
    const { devices, onClose } = latest.current;
    toast.success(`${devices[devices.length - 1].name} is connected`);
    onClose();
  }, [added]);

  const left = code
    ? Math.max(0, Math.ceil((code.expires - Date.now()) / 1000))
    : 0;
  // The digits have one try: a computer that got them wrong used them up.
  // The QR code still adds a phone until it runs out.
  const digitsUsed = status.pairing && !status.pairing_digits;
  const expired = left === 0 || (kind === "computer" && digitsUsed);
  const pill =
    "inline-flex items-center gap-1.5 rounded-full bg-surface-sunk px-3 py-1 text-[13px] text-text-secondary tabular-nums";
  const steps =
    "m-0 list-decimal ps-5 text-start text-caption text-text-secondary";

  return (
    <Window title="Connect a device" width={440} onClose={onClose}>
      <div className="flex min-h-[380px] flex-col items-center gap-4 text-center">
        <Segmented
          label="Device"
          value={kind}
          onChange={setKind}
          options={[
            {
              value: "phone",
              label: (
                <>
                  <PhoneIcon size={14} />
                  Phone
                </>
              ),
            },
            {
              value: "computer",
              label: (
                <>
                  <ComputerIcon size={14} />
                  Computer
                </>
              ),
            },
          ]}
        />
        {!code ? null : expired ? (
          <div className="my-auto flex flex-col items-center gap-3 text-caption text-text-muted">
            This code has expired
            <Button onClick={makeCode}>New code</Button>
          </div>
        ) : kind === "phone" ? (
          code.picture && (
            <>
              <div className="relative rounded-lg bg-white p-3.5">
                <img
                  src={code.picture}
                  alt="QR code"
                  className="block h-[184px] w-[184px]"
                />
                <span className="absolute inset-0 m-auto flex h-10 w-10 items-center justify-center rounded-md bg-[#111111] text-white">
                  <ServerMark size={24} light="#111111" />
                </span>
              </div>
              <span className={pill}>
                <ScanIcon size={14} />
                Scan in the app {clock(left)}
              </span>
              <ol className={steps}>
                <li>Open the app on your phone.</li>
                <li>Choose to scan a code.</li>
                <li>Point the camera at this screen.</li>
              </ol>
            </>
          )
        ) : (
          <>
            <div
              aria-label={code.digits.split("").join(" ")}
              className="mt-6 text-[44px] leading-none font-semibold tracking-[2px] tabular-nums"
            >
              {code.digits.slice(0, 3)} {code.digits.slice(3)}
            </div>
            <span className={pill}>Expires in {clock(left)}</span>
            <ol className={`${steps} mt-2`}>
              <li>Open the app on the other computer.</li>
              <li>Choose to connect to a server.</li>
              <li>Type this code.</li>
            </ol>
          </>
        )}
        {/* Windows asks once to let the server through its firewall. A "no"
            there leaves the other device unable to connect, with no sign why. */}
        {code && !expired && status.system === "Windows" && (
          <p className="m-0 mt-auto text-[13px] text-text-muted">
            Can’t connect? Allow ServeMate in Windows Firewall.
          </p>
        )}
      </div>
    </Window>
  );
}
