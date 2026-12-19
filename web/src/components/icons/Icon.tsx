import type { ComponentType, SVGProps } from "react";
import type { IconDef } from "./glyphs";

export interface IconProps extends Omit<SVGProps<SVGSVGElement>, "children"> {
  /** Width and height in px. Give the size here, not as a class: it picks the drawing. */
  size?: number;
  /** The solid drawing: a selected item, or a mark that must read at a tiny size. */
  filled?: boolean;
}

export type IconComponent = ComponentType<IconProps>;

/** Turns an icon's drawings into a component. It draws in the text colour. */
export const createIcon = (def: IconDef, defaultSize = 20): IconComponent => {
  const Icon = ({
    size = defaultSize,
    filled = false,
    style,
    ...props
  }: IconProps) => {
    const small = size <= 16;
    const glyph =
      (filled && small ? def.smallFilled : undefined) ??
      (filled ? def.filled : undefined) ??
      (small ? def.small : undefined) ??
      def.regular;
    return (
      <svg
        width={size}
        height={size}
        viewBox={`0 0 ${glyph.box} ${glyph.box}`}
        aria-hidden="true"
        style={{ flexShrink: 0, ...style }}
        {...props}
      >
        {glyph.stroke ? (
          <path
            d={glyph.d}
            fill="none"
            stroke="currentColor"
            strokeWidth={glyph.stroke}
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        ) : (
          <path
            d={glyph.d}
            fill="currentColor"
            fillRule={glyph.evenOdd ? "evenodd" : undefined}
          />
        )}
      </svg>
    );
  };
  return Icon;
};
