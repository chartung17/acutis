import { useState, type FormEvent } from "react";
import { api } from "../lib/api";
import type { Account, AccountSyncStatus } from "../types/mail";
import {
  Dialog,
  ErrorNote,
  inputClass,
  primaryButtonClass,
  secondaryButtonClass,
} from "./Dialog";
import { GoogleSignIn, useGoogleAvailable } from "./GoogleSignIn";

interface ManageAccountDialogProps {
  account: Account;
  status: AccountSyncStatus | null;
  onClose: () => void;
  onRemoved: (accountId: number) => void;
}

export function ManageAccountDialog({
  account,
  status,
  onClose,
  onRemoved,
}: ManageAccountDialogProps) {
  const googleAvailable = useGoogleAvailable();
  const [password, setPassword] = useState("");
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = async (action: () => Promise<void>, done: () => void) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await action();
      done();
    } catch (err) {
      setError(String(err));
      setBusy(false);
    }
  };

  const handlePassword = (e: FormEvent) => {
    e.preventDefault();
    void run(() => api.updateAccountPassword(account.id, password), onClose);
  };

  return (
    <Dialog title={account.email} busy={busy} onClose={onClose}>
      <div className="space-y-4 text-xs">
        {status?.message && <ErrorNote>{status.message}</ErrorNote>}

        {googleAvailable && account.provider === "gmail" && (
          <GoogleSignIn
            accountId={account.id}
            email={account.email}
            displayName={account.displayName}
            disabled={busy}
            onSignedIn={onClose}
          />
        )}
        <form onSubmit={handlePassword} className="space-y-2">
          <label className="block">
            <span className="mb-1 block text-slate-500 dark:text-slate-400">
              {account.authType === "oauth2"
                ? "Or switch to an app password"
                : "New password or app password"}
            </span>
            <input
              className={inputClass}
              type="password"
              autoComplete="off"
              required
              value={password}
              onChange={(e) => {
                setPassword(e.target.value);
                setError(null);
              }}
            />
          </label>
          <button type="submit" disabled={busy} className={primaryButtonClass}>
            {busy ? "Working..." : "Update password"}
          </button>
        </form>

        <div className="border-t border-slate-200 pt-3 dark:border-slate-800">
          {confirmRemove ? (
            <div className="space-y-2">
              <p>
                Remove this account? Its mail, drafts and saved sign-in are
                deleted from this computer. Mail on the server is not affected.
              </p>
              <div className="flex gap-2">
                <button
                  type="button"
                  disabled={busy}
                  onClick={() =>
                    void run(
                      () => api.removeAccount(account.id),
                      () => onRemoved(account.id)
                    )
                  }
                  className="rounded-md bg-red-600 px-3 py-1.5 font-medium text-white hover:bg-red-700 disabled:opacity-50"
                >
                  Remove account
                </button>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => setConfirmRemove(false)}
                  className={secondaryButtonClass}
                >
                  Keep it
                </button>
              </div>
            </div>
          ) : (
            <button
              type="button"
              disabled={busy}
              onClick={() => setConfirmRemove(true)}
              className="text-red-600 hover:underline dark:text-red-400"
            >
              Remove account...
            </button>
          )}
        </div>

        {error && <ErrorNote>{error}</ErrorNote>}
        <div className="flex justify-end">
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            className={secondaryButtonClass}
          >
            Close
          </button>
        </div>
      </div>
    </Dialog>
  );
}
