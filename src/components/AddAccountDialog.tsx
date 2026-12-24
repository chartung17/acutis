import { useRef, useState, type FormEvent } from "react";
import { api } from "../lib/api";
import type { ConnectionSecurity, ServerSettings } from "../types/mail";
import {
  Dialog,
  ErrorNote,
  inputClass,
  primaryButtonClass,
  secondaryButtonClass,
} from "./Dialog";
import { GoogleSignIn, useGoogleAvailable } from "./GoogleSignIn";

interface AddAccountDialogProps {
  onClose: () => void;
  onAdded: (accountId: number) => void;
}

const EMPTY_SETTINGS: ServerSettings = {
  provider: "imap",
  imapHost: "",
  imapPort: 993,
  imapSecurity: "tls",
  smtpHost: "",
  smtpPort: 465,
  smtpSecurity: "tls",
  isKnown: false,
  hint: null,
};

function ServerFields({
  label,
  host,
  port,
  security,
  onChange,
}: {
  label: string;
  host: string;
  port: number;
  security: ConnectionSecurity;
  onChange: (patch: {
    host?: string;
    port?: number;
    security?: ConnectionSecurity;
  }) => void;
}) {
  return (
    <fieldset className="grid grid-cols-[1fr_4.5rem_6.5rem] gap-1.5">
      <legend className="mb-1 text-[11px] text-slate-500 dark:text-slate-400">
        {label}
      </legend>
      <input
        aria-label={`${label} address`}
        className={inputClass}
        value={host}
        required
        onChange={(e) => onChange({ host: e.target.value })}
      />
      <input
        aria-label={`${label} port`}
        className={inputClass}
        type="number"
        min={1}
        max={65535}
        value={port}
        required
        onChange={(e) => onChange({ port: Number(e.target.value) })}
      />
      <select
        aria-label={`${label} security`}
        className={inputClass}
        value={security}
        onChange={(e) =>
          onChange({ security: e.target.value as ConnectionSecurity })
        }
      >
        <option value="tls">SSL/TLS</option>
        <option value="starttls">STARTTLS</option>
      </select>
    </fieldset>
  );
}

export function AddAccountDialog({ onClose, onAdded }: AddAccountDialogProps) {
  const [email, setEmail] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [settings, setSettings] = useState<ServerSettings>(EMPTY_SETTINGS);
  const [showServers, setShowServers] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const googleAvailable = useGoogleAvailable();
  // Once the user edits server details, suggestions must not overwrite them.
  const editedRef = useRef(false);
  const latestEmailRef = useRef("");

  const suggest = async (address: string) => {
    latestEmailRef.current = address;
    if (editedRef.current) return settings;
    const found = await api.suggestServerSettings(address).catch(() => null);
    if (latestEmailRef.current !== address || editedRef.current) return settings;
    const next = found ?? EMPTY_SETTINGS;
    setSettings(next);
    setShowServers(found !== null && !found.isKnown);
    return next;
  };

  const edit = (patch: Partial<ServerSettings>) => {
    editedRef.current = true;
    setSettings((prev) => ({ ...prev, ...patch }));
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const current = await suggest(email.trim());
      const id = await api.addAccount({
        email: email.trim(),
        displayName: displayName.trim(),
        provider: current.provider,
        username: username.trim(),
        password,
        imapHost: current.imapHost,
        imapPort: current.imapPort,
        imapSecurity: current.imapSecurity,
        smtpHost: current.smtpHost,
        smtpPort: current.smtpPort,
        smtpSecurity: current.smtpSecurity,
      });
      onAdded(id);
    } catch (err) {
      setError(String(err));
      setBusy(false);
    }
  };

  return (
    <Dialog title="Add email account" busy={busy} onClose={onClose}>
      <form onSubmit={handleSubmit} className="space-y-3 text-xs">
        <label className="block">
          <span className="mb-1 block text-slate-500 dark:text-slate-400">
            Email address
          </span>
          <input
            className={inputClass}
            type="email"
            autoComplete="off"
            autoFocus
            required
            value={email}
            onChange={(e) => {
              setEmail(e.target.value);
              void suggest(e.target.value.trim());
            }}
          />
        </label>
        <label className="block">
          <span className="mb-1 block text-slate-500 dark:text-slate-400">
            Your name (shown to people you write to)
          </span>
          <input
            className={inputClass}
            value={displayName}
            onChange={(e) => setDisplayName(e.target.value)}
          />
        </label>
        {googleAvailable && settings.provider === "gmail" && (
          <>
            <GoogleSignIn
              accountId={null}
              email={email.trim()}
              displayName={displayName.trim()}
              disabled={busy}
              onSignedIn={onAdded}
            />
            <p className="text-slate-500 dark:text-slate-400">
              Or use an app password:
            </p>
          </>
        )}
        <label className="block">
          <span className="mb-1 block text-slate-500 dark:text-slate-400">
            Password or app password
          </span>
          <input
            className={inputClass}
            type="password"
            autoComplete="off"
            required
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
        </label>

        {settings.hint && (
          <p className="rounded border border-amber-200 bg-amber-50 px-2.5 py-1.5 text-amber-900 dark:border-amber-900/50 dark:bg-amber-950/40 dark:text-amber-200">
            {settings.hint}
          </p>
        )}

        <button
          type="button"
          aria-expanded={showServers}
          onClick={() => setShowServers((s) => !s)}
          className="text-blue-600 hover:underline dark:text-blue-400"
        >
          {showServers ? "Hide server settings" : "Server settings"}
        </button>
        {showServers && (
          <div className="space-y-2.5">
            <ServerFields
              label="Incoming (IMAP)"
              host={settings.imapHost}
              port={settings.imapPort}
              security={settings.imapSecurity}
              onChange={(p) =>
                edit({
                  imapHost: p.host ?? settings.imapHost,
                  imapPort: p.port ?? settings.imapPort,
                  imapSecurity: p.security ?? settings.imapSecurity,
                })
              }
            />
            <ServerFields
              label="Outgoing (SMTP)"
              host={settings.smtpHost}
              port={settings.smtpPort}
              security={settings.smtpSecurity}
              onChange={(p) =>
                edit({
                  smtpHost: p.host ?? settings.smtpHost,
                  smtpPort: p.port ?? settings.smtpPort,
                  smtpSecurity: p.security ?? settings.smtpSecurity,
                })
              }
            />
            <label className="block">
              <span className="mb-1 block text-[11px] text-slate-500 dark:text-slate-400">
                Username (if it isn't your email address)
              </span>
              <input
                className={inputClass}
                autoComplete="off"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
              />
            </label>
          </div>
        )}

        {error && <ErrorNote>{error}</ErrorNote>}

        <p className="text-[11px] text-slate-400 dark:text-slate-500">
          Your password is kept in your system's keychain.
        </p>
        <div className="flex justify-end gap-2">
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            className={secondaryButtonClass}
          >
            Cancel
          </button>
          <button type="submit" disabled={busy} className={primaryButtonClass}>
            {busy ? "Signing in..." : "Add account"}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
