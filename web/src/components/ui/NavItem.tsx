import React from "react";
import type { IconComponent } from "../icons/sf";

export const NavItem: React.FC<{
  label: string;
  icon: IconComponent;
  isActive: boolean;
  onClick: () => void;
}> = ({ label, icon: Icon, isActive, onClick }) => (
  <button
    type="button"
    className={`flex h-8 w-full shrink-0 cursor-pointer items-center gap-2.5 rounded-sm ps-2.5 pe-3 transition-colors ${isActive ? "bg-nav-selection text-nav-selection-text" : "text-text-muted hover:bg-overlay-hover"}`}
    onClick={onClick}
    aria-current={isActive ? "page" : undefined}
  >
    <span className="flex w-5 shrink-0 justify-center">
      <Icon filled={isActive} />
    </span>
    <span className="truncate text-caption font-medium">{label}</span>
  </button>
);
