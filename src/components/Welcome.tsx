import { Mail } from "lucide-react";
import { primaryButtonClass, secondaryButtonClass } from "./Dialog";

interface WelcomeProps {
  isSeeding: boolean;
  onAddAccount: () => void;
  onLoadDemo: () => void;
}

export function Welcome({ isSeeding, onAddAccount, onLoadDemo }: WelcomeProps) {
  return (
    <div className="flex flex-1 flex-col items-center justify-center gap-3 text-center">
      <Mail className="h-8 w-8 text-blue-600 dark:text-blue-400" />
      <h1 className="text-base font-semibold">Welcome to Acutis Mail</h1>
      <p className="max-w-sm text-xs text-slate-500 dark:text-slate-400">
        Add an email account to get started. Your mail is stored on this
        computer and goes only to your own mail server.
      </p>
      <div className="flex gap-2">
        <button
          type="button"
          onClick={onAddAccount}
          className={primaryButtonClass}
        >
          Add email account
        </button>
        <button
          type="button"
          disabled={isSeeding}
          onClick={onLoadDemo}
          className={secondaryButtonClass}
        >
          {isSeeding ? "Loading..." : "Try with sample mail"}
        </button>
      </div>
    </div>
  );
}
