# Shared UI (Phase 1)

Tokens (`tokens.ts`) and the shared components used by the redesigned screens. Every color comes from the theme variables, so the components work with all themes, including the light ones and high contrast.

## Graphite theme gate

Graphite is offered only when the build sets `VITE_UI_REDESIGN=true`. `isOfferedTheme()` in `styles/themes.ts` makes a stored or synced Graphite choice fall back to the default theme in other builds.

## Before Graphite can be offered to everyone

Graphite's mint accent needs dark text on it (`--on-primary: #08110e`). Every theme except Graphite sets `--on-primary` to white, so using it changes nothing elsewhere.

Reviewed on 2026-12-17. Text on an accent fill now uses `var(--on-primary)`: role avatars (`.av-admin`, `.av-default`), the voice participant avatar, the permission tick, the switch's check mark, the banner upload box, the V2 "+" tab, the avatar upload placeholder and the diagnostics button. The other white-text declarations sit on dark overlays, red/green/status fills or user-chosen colours, where white is right.

Six buttons (`.dm-request-accept`, `.sb-upload-btn`, `.sb-submit-btn`, `.metrics-period-btn.active`, `.mention-nav-fab`, `.new-conversation-mode button.active`) point at `--accent`, `--color-accent` or `--brand-primary`, which no theme defines. Their background is transparent, so their white text disappears on light themes. The redesign gives them the accent; the classic stylesheet still has the bug.

Still open before Graphite is offered by default: the error boundaries use a fixed blurple fallback (`--color-primary`, also undefined) and the update banner a fixed gradient; both keep white text. Check Graphite on screen before enabling it.

## Dialog migration notes

- The old `Modal` closed on Escape wherever focus was. `Dialog` closes only when focus is inside it, which keeps nested dialogs independent. Check each migrated dialog for code that relied on the old behaviour.
- `Dialog` sits at z-index 2000 (old modal: 50) and inherits the interface scale through `html { zoom }`.
