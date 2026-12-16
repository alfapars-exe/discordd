# Shared UI (Phase 1)

Tokens (`tokens.ts`) and the shared components used by the redesigned screens. Every color comes from the theme variables, so the components work with all themes, including the light ones and high contrast.

## Graphite theme gate

Graphite is offered only when the build sets `VITE_UI_REDESIGN=true`. `isOfferedTheme()` in `styles/themes.ts` makes a stored or synced Graphite choice fall back to the default theme in other builds.

## Before Graphite can be offered to everyone

Graphite's mint accent needs dark text on it (`--on-primary: #08110e`). 29 single-line CSS rules were moved to `var(--on-primary)`. Counted on 2026-12-16, the code still holds:

- 56 CSS declarations of `color: #fff` / `white`. Some of these sit on a `--primary` fill but were not matched: multi-line rules, `color` written before `background`, `--primary-h`, or gradients.
- 10 inline `color: "#fff"` styles in TSX.

Review each one and switch the ones drawn on the accent to `var(--on-primary)`. Graphite must not appear in the default theme list until that is done.

## Dialog migration notes

- The old `Modal` closed on Escape wherever focus was. `Dialog` closes only when focus is inside it, which keeps nested dialogs independent. Check each migrated dialog for code that relied on the old behaviour.
- `Dialog` sits at z-index 2000 (old modal: 50) and inherits the interface scale through `html { zoom }`.
