import type { ReactNode } from "react";
import {
  Tooltip,
  TooltipArrow,
  TooltipContent,
  TooltipTrigger,
} from "@ui-sdk/react/tooltip";

/**
 * The (i) button beside a setting's title. Its tip shows on hover, on
 * keyboard focus and on a press, and flips below when short of room above.
 */
export function InfoTooltip({
  position = "top",
  children,
}: {
  position?: "top" | "bottom";
  children: ReactNode;
}) {
  return (
    <Tooltip toggleable delay={0}>
      <TooltipTrigger
        aria-label="More information"
        className="flex cursor-help select-none text-text-whisper transition-colors duration-200 hover:text-accent"
      >
        <svg
          className="h-4 w-4"
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
          aria-hidden="true"
        >
          <path
            strokeLinecap="round"
            strokeLinejoin="round"
            strokeWidth={2}
            d="M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </TooltipTrigger>
      <TooltipContent
        side={position}
        sideOffset={8}
        collisionPadding={12}
        arrowPadding={12}
        className="info-tooltip w-[200px] overflow-visible rounded-md border border-border bg-surface-raised px-3 py-2 whitespace-normal text-text-primary shadow-lifted"
      >
        {children}
        <TooltipArrow className="absolute left-(--arrow-offset) h-0 w-0 -translate-x-1/2 border-x-[6px] border-t-[6px] border-x-transparent border-t-border data-[side=bottom]:bottom-full data-[side=bottom]:rotate-180 data-[side=top]:top-full" />
      </TooltipContent>
    </Tooltip>
  );
}
