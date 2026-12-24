import { useEffect, useRef, useState } from "react";
import { api } from "../lib/api";
import { ErrorNote, primaryButtonClass } from "./Dialog";

interface GoogleSignInProps {
  /** The account to sign in again, or null to add one. */
  accountId: number | null;
  /** The address to sign in with. */
  email: string;
  displayName: string;
  disabled: boolean;
  onSignedIn: (accountId: number) => void;
}

/** Whether this build can sign in with Google. False until known. */
export function useGoogleAvailable(): boolean {
  const [available, setAvailable] = useState(false);
  useEffect(() => {
    let active = true;
    api
      .googleSignInAvailable()
      .then((yes) => active && setAvailable(yes))
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, []);
  return available;
}

/** Signs in through the system browser. Unmounting cancels a sign-in that is still waiting. */
export function GoogleSignIn({
  accountId,
  email,
  displayName,
  disabled,
  onSignedIn,
}: GoogleSignInProps) {
  const [waiting, setWaiting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const waitingRef = useRef(false);
  const mountedRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (waitingRef.current) void api.cancelGoogleSignIn();
    };
  }, []);

  const signIn = async () => {
    waitingRef.current = true;
    setWaiting(true);
    setError(null);
    try {
      const id = await api.signInWithGoogle(accountId, email, displayName);
      waitingRef.current = false;
      // Too late to cancel. The dialog open now, if any, isn't the one that asked.
      if (mountedRef.current) onSignedIn(id);
    } catch (err) {
      waitingRef.current = false;
      if (!mountedRef.current) return;
      setWaiting(false);
      setError(String(err));
    }
  };

  return (
    <div className="space-y-2">
      <button
        type="button"
        disabled={disabled || waiting}
        onClick={() => void signIn()}
        className={primaryButtonClass}
      >
        {waiting ? "Waiting for your browser..." : "Sign in with Google"}
      </button>
      {error && <ErrorNote>{error}</ErrorNote>}
    </div>
  );
}
