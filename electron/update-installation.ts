import { appendDiagnostic, flushDiagnostics } from "./diagnostic-log";

/** Share one install attempt across notification, tray and renderer entry points. */
type InstallationErrors = {
  on: (event: "error", listener: () => void) => unknown;
  removeListener: (event: "error", listener: () => void) => unknown;
};

export function createUpdateInstallationGate(requested: () => void = () => undefined): (install: () => void, errors?: InstallationErrors) => void {
  let installing = false;
  return (install, errors) => {
    if (installing) return;
    installing = true;
    requested();
    let reportedFailure = false;
    const failed = () => { reportedFailure = true; };
    // electron-updater may report a failed synchronous install through its
    // error event instead of throwing. Observe only this call's execution.
    errors?.on("error", failed);
    try {
      install();
      if (reportedFailure) installing = false;
    } catch (error) {
      installing = false;
      throw error;
    } finally {
      errors?.removeListener("error", failed);
    }
  };
}

const installOnce = createUpdateInstallationGate(() => {
  appendDiagnostic({ category: "updater", msg: "update_install_requested" });
  // The installer can force-kill this process before the next timed flush.
  flushDiagnostics();
});
let replacement: (() => void) | null = null;

/** Set only by the desktop bridge, which must export the profile first. */
export function replaceInstallation(install: (() => void) | null): void {
  replacement = install;
}

export const requestUpdateInstallation: typeof installOnce = (install, errors) => {
  if (replacement) replacement(); else installOnce(install, errors);
};
