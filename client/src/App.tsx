import { useEffect, useState, lazy, Suspense } from "react";
import { useTranslation } from "react-i18next";
import { Routes, Route, Navigate, useLocation } from "react-router-dom";
import { useAuthStore } from "./stores/authStore";
import { useSettingsStore } from "./stores/settingsStore";
import CustomTitleBar from "./components/layout/CustomTitleBar";
import UpdateBanner from "./components/shared/UpdateBanner";
import { isDesktopShell, isNativeApp } from "./utils/constants";
import { logToServer } from "./api/clientLog";
import { ALL_NAMESPACES, ensureNamespaces } from "./i18n";
import StartupPreview from "./components/shared/StartupPreview";
import { readStartupCache } from "./utils/startupCache";
import { usePreferencesSync } from "./hooks/usePreferencesSync";
import { getDesktopApi } from "./platform/desktop";

// Lazy-load route components so each path bundles separately. The
// initial JS that has to ship before the first paint is just App.tsx +
// the auth-stores + the title bar / update banner — everything else
// arrives only when its route is matched. Trade-off: a 50-150ms
// loading flash on first route entry (mitigated by the shared
// spinner fallback below) in exchange for ~40% smaller first paint.
const LandingPage = lazy(async () => { await ensureNamespaces(["landing"]); return import("./components/landing/LandingPage"); });
const PrivacyPage = lazy(async () => { await ensureNamespaces(["privacy"]); return import("./components/landing/PrivacyPage"); });
const TermsPage = lazy(async () => { await ensureNamespaces(["terms"]); return import("./components/landing/TermsPage"); });
const LoginPage = lazy(async () => { await ensureNamespaces(["auth"]); return import("./components/auth/LoginPage"); });
const RegisterPage = lazy(async () => { await ensureNamespaces(["auth"]); return import("./components/auth/RegisterPage"); });
const ForgotPasswordPage = lazy(async () => { await ensureNamespaces(["auth"]); return import("./components/auth/ForgotPasswordPage"); });
const ResetPasswordPage = lazy(async () => { await ensureNamespaces(["auth"]); return import("./components/auth/ResetPasswordPage"); });
const VerifyEmailPage = lazy(async () => { await ensureNamespaces(["auth"]); return import("./components/auth/VerifyEmailPage"); });
const InviteJoinPage = lazy(async () => { await ensureNamespaces(["servers", "auth"]); return import("./components/servers/InviteJoinPage"); });
let layoutRequest: Promise<typeof import("./components/layout/AppLayout")> | undefined;
function loadAppLayout() {
  return layoutRequest ??= Promise.all([ensureNamespaces(ALL_NAMESPACES), import("./components/layout/AppLayout")])
    .then(([, module]) => module).catch(error => { layoutRequest = undefined; throw error; });
}
const AppLayout = lazy(loadAppLayout);

/**
 * App — Root component. Handles routing and auth initialization.
 * Shows loading spinner until auth state is resolved, then routes
 * to /channels (authenticated) or /login (unauthenticated).
 */
function App() {
  const location = useLocation();
  const [startupSnapshot] = useState(readStartupCache);
  usePreferencesSync();
  const { t } = useTranslation("common");
  const initialize = useAuthStore((s) => s.initialize);
  const isInitialized = useAuthStore((s) => s.isInitialized);
  const initPhase = useAuthStore((s) => s.initPhase);
  const user = useAuthStore((s) => s.user);
  const blurEnabled = useSettingsStore((s) => s.blurEnabled);
  const blurStrength = useSettingsStore((s) => s.blurStrength);
  const transparentBackground = useSettingsStore((s) => s.transparentBackground);

  useEffect(() => {
    if (startupSnapshot) void loadAppLayout().catch(() => { /* lazy route offers the normal error boundary */ });
    void initialize();
  }, [initialize, startupSnapshot]);

  // Drain any persisted crash record from the previous Electron launch and
  // ship it to /api/client-log. Fires on every transition to authenticated
  // state — the IPC handler atomically reads+deletes the file, so a second
  // call sees null. The crash that triggered the previous shutdown is
  // ALWAYS reported here; live crashes never go through this path.
  //
  // The message embeds kind/reason/processType so the admin panel's list
  // view (which shows the message column only) is self-describing —
  // before this the row read `electron_crash` and you had to open the
  // metadata blob to learn what actually died. Prefix stays
  // `electron_crash:` so existing greps still match.
  useEffect(() => {
    if (!user || !isDesktopShell()) return;
    const api = getDesktopApi();
    if (!api?.consumeLastCrash) return;
    api
      .consumeLastCrash()
      .then((record) => {
        if (!record) return;
        const level =
          record.kind === "render-process-gone" ? "error" : "warn";
        const messageParts = ["electron_crash", record.kind, record.reason];
        if (record.processType) messageParts.push(record.processType);
        const message = messageParts.join(":");
        void logToServer(level, message, {
          kind: record.kind,
          reason: record.reason,
          exitCode: record.exitCode,
          serviceName: record.serviceName,
          processType: record.processType,
          occurredAt: record.occurredAt,
          dumpFile: record.dumpFile,
        });
      })
      .catch(() => {
        /* IPC failure is non-fatal — next launch will retry if needed */
      });
  }, [user]);

  // Apply blur + transparent classes at root level so they also affect
  // pre-auth pages (login, register, landing). --blur-radius drives the
  // backdrop-filter blur() argument in globals.css (body.blur-enabled);
  // it's written here (not blur-disabled) since it's a no-op while blur
  // is off, and the CSS fallback (20px) already matches the store default.
  useEffect(() => {
    document.body.classList.toggle("blur-enabled", blurEnabled);
    document.body.classList.toggle("blur-disabled", !blurEnabled);
    document.documentElement.style.setProperty("--blur-radius", `${blurStrength}px`);
  }, [blurEnabled, blurStrength]);

  useEffect(() => {
    document.documentElement.classList.toggle("transparent-bg", transparentBackground);
    document.body.classList.toggle("transparent-bg", transparentBackground);
  }, [transparentBackground]);

  if (!isInitialized && location.pathname !== "/verify-email") {
    const status = initPhase === "waking" ? t("serverWaking", { defaultValue: t("loading") }) : t("restoringSession");
    const spinner = startupSnapshot ? <StartupPreview snapshot={startupSnapshot} status={status} /> : (
      <div className="app-loading">
        <div className="app-loading-inner">
          <div className="app-loading-spinner" />
          <p className="app-loading-text">
            {initPhase === "waking" ? t("serverWaking", { defaultValue: t("loading") }) : t("loading")}
          </p>
        </div>
      </div>
    );

    if (isDesktopShell()) {
      return (
        <div className="electron-app-wrapper">
          <CustomTitleBar />
          {spinner}
        </div>
      );
    }

    return spinner;
  }

  // Update banner (downloading + ready states for Electron, redeploy nudge
  // for web) is rendered globally inside AppLayout via <UpdateBanner />.
  // No need for App.tsx to wire it separately — single source of truth.

  const routes = (
    <Routes>
      {/* Landing — native apps (Electron/Capacitor) skip to login directly */}
      <Route
        path="/"
        element={
          user ? (
            <Navigate to="/channels" replace />
          ) : isNativeApp() ? (
            <Navigate to="/login" replace />
          ) : (
            <LandingPage />
          )
        }
      />

      {/* Auth pages — unauthenticated only */}
      <Route
        path="/login"
        element={user ? <Navigate to="/channels" replace /> : <LoginPage />}
      />
      <Route
        path="/register"
        element={user ? <Navigate to="/channels" replace /> : <RegisterPage />}
      />
      <Route
        path="/forgot-password"
        element={user ? <Navigate to="/channels" replace /> : <ForgotPasswordPage />}
      />
      <Route
        path="/reset-password"
        element={user ? <Navigate to="/channels" replace /> : <ResetPasswordPage />}
      />

      {/* Legal pages — public */}
      <Route path="/verify-email" element={<VerifyEmailPage />} />
      <Route path="/privacy" element={<PrivacyPage />} />
      <Route path="/terms" element={<TermsPage />} />

      {/* Invite join — auth check is handled inside InviteJoinPage */}
      <Route path="/invite/:code" element={<InviteJoinPage />} />

      {/* Main app — authenticated only */}
      <Route
        path="/channels/*"
        element={user ? <AppLayout /> : <Navigate to="/login" replace />}
      />

      {/* Default redirect — unknown routes */}
      <Route
        path="*"
        element={
          <Navigate to={user ? "/channels" : isNativeApp() ? "/login" : "/"} replace />
        }
      />
    </Routes>
  );

  // Shared Suspense fallback — the same spinner shown during auth init.
  // Re-using it keeps the perceived transition consistent regardless of
  // whether the lazy chunk arrives in 5ms (cached) or 500ms (cold load).
  const lazyFallback = (
    <div className="app-loading">
      <div className="app-loading-inner">
        <div className="app-loading-spinner" />
        <p className="app-loading-text">{t("loading")}</p>
      </div>
    </div>
  );

  const wrappedRoutes = <Suspense fallback={lazyFallback}>{routes}</Suspense>;

  if (isDesktopShell()) {
    return (
      <div className="electron-app-wrapper">
        <CustomTitleBar />
        <UpdateBanner />
        {wrappedRoutes}
      </div>
    );
  }

  return (
    <>
      <UpdateBanner />
      {wrappedRoutes}
    </>
  );
}

export default App;
