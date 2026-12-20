import { createIcon } from "./Icon";
import * as glyphs from "./glyphs";

export type { IconComponent, IconProps } from "./Icon";

// The page's icons. Each has a default size; pass `size` to change it.
export const MagnifyingGlassIcon = createIcon(glyphs.search, 16);
export const WarningSmallIcon = createIcon(glyphs.warning, 14);
export const XmarkIcon = createIcon(glyphs.dismiss, 16);
export const CheckmarkIcon = createIcon(glyphs.checkmark, 16);
export const PlusIcon = createIcon(glyphs.add, 16);
export const DownloadIcon = createIcon(glyphs.arrowDownload, 14);
export const TrashIcon = createIcon(glyphs.trash, 14);
/** A broken ring; spin it with `animate-spin`. */
export const SpinnerIcon = createIcon(glyphs.spinner, 16);
export const ChevronRightIcon = createIcon(glyphs.chevronRight, 14);
export const ChevronUpDownIcon = createIcon(glyphs.chevronUpDown, 14);
export const ExternalLinkIcon = createIcon(glyphs.open, 14);
export const RefreshIcon = createIcon(glyphs.refresh, 14);
export const SignOutIcon = createIcon(glyphs.logOut, 14);

export const SlidersIcon = createIcon(glyphs.options);
export const SparklesIcon = createIcon(glyphs.sparkle);
export const MoreHorizontalIcon = createIcon(glyphs.moreHorizontal, 16);
