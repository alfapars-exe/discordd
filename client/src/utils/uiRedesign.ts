import { UI_SHELL_V2 } from "./uiShell";

/**
 * Phase 1 redesign flag. Off unless the build sets VITE_UI_REDESIGN=true, so
 * shipping builds keep today's look until the new screens are approved.
 */
export const isUiRedesignEnabled = (value: string | undefined): boolean => value === "true";

export const UI_REDESIGN = isUiRedesignEnabled(import.meta.env.VITE_UI_REDESIGN);

/** The redesigned shell builds on the V2 shell, so it needs both flags. */
export const SHELL_REDESIGN = UI_SHELL_V2 && UI_REDESIGN;
