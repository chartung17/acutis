import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import type { SettingsView, UpdateStatus } from "../types/mail";
import { SettingsDialog } from "./SettingsDialog";

const view: SettingsView = {
  settings: { closeToTray: true, notifyNewMail: true, checkForUpdates: true },
  startAtLogin: false,
  hasTray: true,
};

const upToDate: UpdateStatus = {
  isSupported: true,
  currentVersion: "1.0.0",
  phase: "idle",
  newVersion: null,
  hasChecked: true,
  error: null,
};

const show = (status: UpdateStatus | null, onInstallUpdate = vi.fn()) =>
  render(
    <SettingsDialog
      updateStatus={status}
      onInstallUpdate={onInstallUpdate}
      onClose={vi.fn()}
    />
  );

describe("SettingsDialog", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(api, "getSettings").mockResolvedValue(view);
  });

  it("saves a change, and takes it back if that fails", async () => {
    const save = vi
      .spyOn(api, "changeSetting")
      .mockResolvedValueOnce()
      .mockRejectedValueOnce("disk full");
    show(null);
    const notify = await screen.findByLabelText("Notify me about new mail");
    fireEvent.click(notify);
    expect(screen.getByRole("button", { name: "Close" })).toBeDisabled();
    await waitFor(() => expect(notify).toBeEnabled());
    expect(screen.getByRole("button", { name: "Close" })).toBeEnabled();
    expect(save).toHaveBeenCalledWith("notifyNewMail", false);
    expect(notify).not.toBeChecked();

    fireEvent.click(notify);
    expect(await screen.findByRole("alert")).toHaveTextContent("disk full");
    expect(notify).not.toBeChecked();
  });

  it("changes starting at login separately", async () => {
    const save = vi.spyOn(api, "changeSetting").mockResolvedValue();
    const start = vi.spyOn(api, "setStartAtLogin").mockResolvedValue();
    show(null);
    fireEvent.click(await screen.findByLabelText(/Start when I log in/));
    await waitFor(() => expect(start).toHaveBeenCalledWith(true));
    expect(save).not.toHaveBeenCalled();
  });

  it("only offers the tray where there is one", async () => {
    vi.mocked(api.getSettings).mockResolvedValue({ ...view, hasTray: false });
    show(null);
    await screen.findByLabelText("Notify me about new mail");
    expect(screen.queryByLabelText(/Keep running/)).toBeNull();
  });

  it("offers an update, or a check for one", async () => {
    const check = vi.spyOn(api, "checkForUpdate").mockResolvedValue();
    const install = vi.fn();
    const { unmount } = show(upToDate, install);
    expect(screen.getByRole("status")).toHaveTextContent("up to date");
    fireEvent.click(screen.getByRole("button", { name: "Check for updates" }));
    expect(check).toHaveBeenCalled();
    unmount();

    show({ ...upToDate, newVersion: "1.1.0" }, install);
    expect(screen.getByRole("status")).toHaveTextContent("1.1.0 is available");
    fireEvent.click(screen.getByRole("button", { name: "Update and restart" }));
    expect(install).toHaveBeenCalled();
  });
});
