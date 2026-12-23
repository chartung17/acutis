import { useEffect, useRef, type ReactNode } from "react";

interface DialogProps {
  title: string;
  /** While busy, the dialog can't be dismissed. */
  busy?: boolean;
  onClose: () => void;
  children: ReactNode;
}

/** Modal built on the native <dialog>, which handles focus trapping and Escape. */
export function Dialog({ title, busy = false, onClose, children }: DialogProps) {
  const ref = useRef<HTMLDialogElement | null>(null);

  useEffect(() => {
    const el = ref.current;
    if (el && !el.open) el.showModal();
  }, []);

  return (
    <dialog
      ref={ref}
      aria-label={title}
      onCancel={(e) => {
        e.preventDefault();
        if (!busy) onClose();
      }}
      // Keep typing in the dialog from triggering the mail list's single-key shortcuts.
      onKeyDown={(e) => e.stopPropagation()}
      className="m-auto w-[440px] max-w-[92vw] rounded-lg border border-slate-200 bg-white p-0 text-slate-900 shadow-2xl backdrop:bg-slate-900/40 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100"
    >
      <div className="p-5">
        <h2 className="mb-3 text-sm font-semibold">{title}</h2>
        {children}
      </div>
    </dialog>
  );
}

export const inputClass =
  "w-full rounded border border-slate-300 bg-white px-2 py-1.5 text-xs text-slate-900 outline-none focus:border-blue-500 dark:border-slate-700 dark:bg-slate-950 dark:text-slate-100";

export const primaryButtonClass =
  "rounded-md bg-blue-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50";

export const secondaryButtonClass =
  "rounded-md border border-slate-300 px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-100 disabled:opacity-50 dark:border-slate-700 dark:text-slate-200 dark:hover:bg-slate-800";

export function ErrorNote({ children }: { children: ReactNode }) {
  return (
    <p
      role="alert"
      className="rounded border border-red-200 bg-red-50 px-2.5 py-1.5 text-xs text-red-800 dark:border-red-900/60 dark:bg-red-950/50 dark:text-red-200"
    >
      {children}
    </p>
  );
}
