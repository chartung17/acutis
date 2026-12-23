import type { UpdateStatus } from "../types/mail";

interface UpdateBannerProps {
  status: UpdateStatus;
  onInstall: () => void;
  onDismiss: () => void;
}

/** Offers a newer version, and shows how installing it goes. */
export function UpdateBanner({
  status,
  onInstall,
  onDismiss,
}: UpdateBannerProps) {
  const isBusy = status.phase === "downloading" || status.phase === "installing";
  return (
    <div
      role="status"
      className="flex items-center gap-3 border-b border-blue-200 bg-blue-50 px-3 py-1.5 text-xs text-blue-900 dark:border-blue-900 dark:bg-blue-950/60 dark:text-blue-200"
    >
      <span className="flex-1">
        {status.error ??
          (isBusy
            ? `Updating to Acutis Mail ${status.newVersion}…`
            : `Acutis Mail ${status.newVersion} is available.`)}
      </span>
      {!isBusy && (
        <>
          <button
            type="button"
            onClick={onInstall}
            className="rounded bg-blue-600 px-2.5 py-0.5 font-medium text-white hover:bg-blue-700"
          >
            {status.error ? "Try again" : "Update and restart"}
          </button>
          <button type="button" onClick={onDismiss} className="hover:underline">
            Later
          </button>
        </>
      )}
    </div>
  );
}
