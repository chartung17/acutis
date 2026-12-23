import { useEffect, useState, type ReactNode } from "react";
import { api } from "../lib/api";
import type { Settings, SettingsView, UpdateStatus } from "../types/mail";
import {
  Dialog,
  ErrorNote,
  primaryButtonClass,
  secondaryButtonClass,
} from "./Dialog";

const WEBSITE = "https://chartung17.github.io/acutis/";

interface SettingsDialogProps {
  updateStatus: UpdateStatus | null;
  onInstallUpdate: () => void;
  onClose: () => void;
}

function Option({
  label,
  help,
  checked,
  disabled = false,
  onChange,
}: {
  label: string;
  help?: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (on: boolean) => void;
}) {
  return (
    <label className="flex items-start gap-2 text-xs">
      <input
        type="checkbox"
        className="mt-0.5"
        checked={checked}
        disabled={disabled}
        onChange={(e) => onChange(e.target.checked)}
      />
      <span>
        {label}
        {help && (
          <span className="block text-slate-500 dark:text-slate-400">
            {help}
          </span>
        )}
      </span>
    </label>
  );
}

function Link({ page, children }: { page: string; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={() => void api.openExternalUrl(WEBSITE + page).catch(() => {})}
      className="text-blue-600 hover:underline dark:text-blue-400"
    >
      {children}
    </button>
  );
}

function updateText(status: UpdateStatus): string {
  if (!status.isSupported) return "This build doesn't update itself.";
  if (status.phase === "checking") return "Checking for updates…";
  if (status.newVersion) return `Version ${status.newVersion} is available.`;
  return status.hasChecked ? "Acutis Mail is up to date." : "";
}

export function SettingsDialog({
  updateStatus,
  onInstallUpdate,
  onClose,
}: SettingsDialogProps) {
  const [view, setView] = useState<SettingsView | null>(null);
  const [isSaving, setIsSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api
      .getSettings()
      .then(setView)
      .catch((err) => setError(String(err)));
  }, []);

  /** Shows the change at once, and takes it back if it can't be saved. */
  const change = async (next: SettingsView, save: () => Promise<void>) => {
    const previous = view;
    setView(next);
    setIsSaving(true);
    setError(null);
    try {
      await save();
    } catch (err) {
      setView(previous);
      setError(String(err));
    } finally {
      setIsSaving(false);
    }
  };

  const set = (patch: Partial<Settings>) => {
    if (!view) return;
    const settings = { ...view.settings, ...patch };
    void change({ ...view, settings }, () => api.saveSettings(settings));
  };

  const isUpdating =
    updateStatus?.phase === "downloading" ||
    updateStatus?.phase === "installing";

  return (
    <Dialog title="Settings" onClose={onClose}>
      <div className="space-y-4">
        {view && (
          <div className="space-y-2.5">
            <Option
              label="Notify me about new mail"
              checked={view.settings.notifyNewMail}
              disabled={isSaving}
              onChange={(notifyNewMail) => set({ notifyNewMail })}
            />
            {view.hasTray && (
              <Option
                label="Keep running when I close the window"
                help="Acutis stays in the system tray and keeps checking for mail."
                checked={view.settings.closeToTray}
                disabled={isSaving}
                onChange={(closeToTray) => set({ closeToTray })}
              />
            )}
            {view.startAtLogin !== null && (
              <Option
                label="Start when I log in"
                help={view.hasTray ? "Acutis starts in the system tray." : undefined}
                checked={view.startAtLogin}
                disabled={isSaving}
                onChange={(startAtLogin) =>
                  void change({ ...view, startAtLogin }, () =>
                    api.setStartAtLogin(startAtLogin)
                  )
                }
              />
            )}
            {updateStatus?.isSupported && (
              <Option
                label="Check for updates automatically"
                checked={view.settings.checkForUpdates}
                disabled={isSaving}
                onChange={(checkForUpdates) => set({ checkForUpdates })}
              />
            )}
          </div>
        )}
        {error && <ErrorNote>{error}</ErrorNote>}

        {updateStatus && (
          <div className="space-y-2 border-t border-slate-200 pt-3 text-xs dark:border-slate-700">
            <p>
              Acutis Mail {updateStatus.currentVersion}
              <span
                role="status"
                className="block text-slate-500 dark:text-slate-400"
              >
                {updateText(updateStatus)}
              </span>
            </p>
            {updateStatus.error && <ErrorNote>{updateStatus.error}</ErrorNote>}
            {updateStatus.isSupported &&
              (updateStatus.newVersion ? (
                <button
                  type="button"
                  className={primaryButtonClass}
                  disabled={isUpdating}
                  onClick={onInstallUpdate}
                >
                  {isUpdating ? "Updating…" : "Update and restart"}
                </button>
              ) : (
                <button
                  type="button"
                  className={secondaryButtonClass}
                  disabled={updateStatus.phase !== "idle"}
                  // A failure is part of the status.
                  onClick={() => void api.checkForUpdate().catch(() => {})}
                >
                  Check for updates
                </button>
              ))}
          </div>
        )}

        <div className="flex items-center justify-between text-xs">
          <span className="flex gap-3">
            <Link page="privacy.html">Privacy policy</Link>
            <Link page="terms.html">Terms of service</Link>
          </span>
          <button
            type="button"
            className={secondaryButtonClass}
            onClick={onClose}
          >
            Close
          </button>
        </div>
      </div>
    </Dialog>
  );
}
