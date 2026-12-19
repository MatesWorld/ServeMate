import { createCn } from "cn/config";

/**
 * Joins class names, and lets a later class win over an earlier one that
 * sets the same thing: `cn("px-3 text-caption", "px-4")` is "text-caption
 * px-4". The shadcn components (`components.json`) use it. It knows the
 * app's own text styles and shadows (`src/styles/tailwind-theme.css`): it
 * would take `text-caption` for a colour otherwise, and drop it beside
 * `text-text-primary`.
 */
export const cn = createCn({
  extend: {
    theme: {
      text: [
        "heading-1",
        "heading-2",
        "heading-3",
        "title",
        "body-md",
        "body-sm",
        "button",
        "caption",
        "eyebrow",
      ],
      shadow: ["soft", "lifted"],
    },
  },
});
