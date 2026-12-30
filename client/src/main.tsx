import "./bootstrapPreferences";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter, HashRouter } from "react-router-dom";
import { i18nReady } from "./i18n";
import "./styles/globals.css";
import "./styles/product-navigation.css";
import "./styles/ui-shell-v2.css";
import "./styles/voice-settings-shell.css";
import { UI_SHELL_V2 } from "./utils/uiShell";
import { SHELL_REDESIGN } from "./utils/uiRedesign";
import "./utils/screenShareCursorPatch"; // Wire user's cursor preference into getDisplayMedia
import "./stores/accessibilityStore"; // Side-effect: applyAccessibility(initial) on module load
import App from "./App";
import ErrorBoundary from "./components/shared/ErrorBoundary";
import { isNativeApp } from "./utils/constants";
import { configureMobileUI, initAppLifecycle } from "./utils/nativePlugins";
import { installGlobalErrorLogger } from "./api/globalErrorLogger";
import { installScreenPickerDiagnosticForwarder } from "./api/screenPickerDiagnostic";
import { initSentry } from "./monitoring/sentry";
import { prepareWindowsVoiceTransport } from "./audio/prepareWindowsVoiceTransport";

// Asynchronous GPU capability discovery; no microphone or camera capture.
void prepareWindowsVoiceTransport();

// Native shells (Electron file://, Capacitor capacitor://) don't support HTML5 History API.
// Web uses BrowserRouter for clean URLs. Capitalized (JSX requires it for <Router>) but
// never exported or Fast-Refreshed -- this is the app entry point, mounted once.
// eslint-disable-next-line react-refresh/only-export-components
const Router = isNativeApp() ? HashRouter : BrowserRouter;
document.documentElement.classList.toggle("ui-v2", UI_SHELL_V2);
document.documentElement.classList.toggle("ui-redesign", SHELL_REDESIGN);
// Load the redesign skin up front so the title bar is right on the login screen too.
if (SHELL_REDESIGN) void import("./styles/ui-redesign.css");

// Configure mobile-specific UI (safe area insets, status bar, keyboard) — no-op on web/Electron
void configureMobileUI();

// Initialize app lifecycle listeners (background/foreground, back button) — no-op on web/Electron
void initAppLifecycle().catch(() => {
  console.warn("[main] App lifecycle listeners could not start");
});

// Capture window-level errors / unhandled rejections / online-offline events
// for the admin Uygulama Günlükleri panel. Idempotent — safe under StrictMode.
installGlobalErrorLogger();

// Forward main-process screen picker diagnostics to /client-log. Only
// active in Electron; no-op otherwise. Idempotent. See plan
// info-ws-ramses-user-spicy-cascade.md for the diagnosis flow.
installScreenPickerDiagnosticForwarder();

// DSN-gated — no-op when VITE_SENTRY_DSN isn't set (local dev / self-host).
// Called before the render so early render-time errors are also captured.
initSentry();

void i18nReady.then((ready) => {
  if (!ready) {
    document.getElementById("root")!.textContent = "Dil dosyaları yüklenemedi. Lütfen uygulamayı yeniden açın. / Unable to load language files. Please reopen the app.";
    return;
  }
  createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ErrorBoundary>
      <Router>
        <App />
      </Router>
    </ErrorBoundary>
  </StrictMode>
);
});
