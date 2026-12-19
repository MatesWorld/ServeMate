/** ServeMate's mark: a server, two stacked units with their lights. */
export function ServerMark({
  size = 26,
  light = "var(--color-surface)",
}: {
  size?: number;
  /** The colour of the lights, on the mark's own colour. */
  light?: string;
}) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 26 26"
      aria-hidden="true"
      style={{ flexShrink: 0 }}
    >
      <rect x="3" y="4" width="20" height="8" rx="2.5" fill="currentColor" />
      <rect x="3" y="14" width="20" height="8" rx="2.5" fill="currentColor" />
      <circle cx="7.5" cy="8" r="1.4" fill={light} />
      <circle cx="7.5" cy="18" r="1.4" fill={light} />
    </svg>
  );
}

/** ServeMate's name, with its mark. */
export function Logo() {
  return (
    <h1 className="m-0 flex items-center gap-2 text-[20px] leading-none font-semibold tracking-[-0.5px]">
      <ServerMark />
      ServeMate
    </h1>
  );
}
