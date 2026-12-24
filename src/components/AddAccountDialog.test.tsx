import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import type { ServerSettings } from "../types/mail";
import { AddAccountDialog } from "./AddAccountDialog";

const gmail: ServerSettings = {
  provider: "gmail",
  imapHost: "imap.gmail.com",
  imapPort: 993,
  imapSecurity: "tls",
  smtpHost: "smtp.gmail.com",
  smtpPort: 465,
  smtpSecurity: "tls",
  isKnown: true,
  hint: "Gmail needs an app password.",
};

const guess: ServerSettings = {
  ...gmail,
  provider: "imap",
  imapHost: "imap.example.org",
  smtpHost: "smtp.example.org",
  isKnown: false,
  hint: null,
};

function fill(email: string) {
  fireEvent.change(screen.getByLabelText("Email address"), {
    target: { value: email },
  });
  fireEvent.change(screen.getByLabelText("Password or app password"), {
    target: { value: "secret" },
  });
}

const submit = () =>
  fireEvent.click(screen.getByRole("button", { name: "Add account" }));

describe("AddAccountDialog", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(api, "googleSignInAvailable").mockResolvedValue(false);
  });

  it("fills in known servers and reports a rejected sign-in", async () => {
    vi.spyOn(api, "suggestServerSettings").mockResolvedValue(gmail);
    const add = vi
      .spyOn(api, "addAccount")
      .mockRejectedValueOnce("Sign-in failed")
      .mockResolvedValueOnce(5);
    const onAdded = vi.fn();
    render(<AddAccountDialog onClose={vi.fn()} onAdded={onAdded} />);

    fill("someone@gmail.com");
    expect(
      await screen.findByText("Gmail needs an app password.")
    ).toBeInTheDocument();
    submit();
    expect(await screen.findByRole("alert")).toHaveTextContent("Sign-in failed");
    expect(onAdded).not.toHaveBeenCalled();

    submit();
    await waitFor(() => expect(onAdded).toHaveBeenCalledWith(5));
    expect(add).toHaveBeenLastCalledWith(
      expect.objectContaining({
        email: "someone@gmail.com",
        provider: "gmail",
        imapHost: "imap.gmail.com",
        password: "secret",
      })
    );
  });

  it("offers Google sign-in for Gmail and cancels it when closed", async () => {
    vi.spyOn(api, "googleSignInAvailable").mockResolvedValue(true);
    vi.spyOn(api, "suggestServerSettings").mockImplementation(async (email) =>
      email.endsWith("@gmail.com") ? gmail : guess
    );
    let finish: (id: number) => void = () => {};
    const signIn = vi
      .spyOn(api, "signInWithGoogle")
      .mockRejectedValueOnce("Sign-in failed: access was not granted")
      .mockReturnValue(new Promise((resolve) => (finish = resolve)));
    const onAdded = vi.fn();
    const cancel = vi.spyOn(api, "cancelGoogleSignIn").mockResolvedValue();
    const { unmount } = render(
      <AddAccountDialog onClose={vi.fn()} onAdded={onAdded} />
    );

    fill("me@example.org");
    await screen.findByLabelText("Incoming (IMAP) address");
    const name = "Sign in with Google";
    expect(screen.queryByRole("button", { name })).not.toBeInTheDocument();
    fill("me@gmail.com");
    fireEvent.click(await screen.findByRole("button", { name }));
    expect(await screen.findByRole("alert")).toHaveTextContent("not granted");

    fireEvent.click(screen.getByRole("button", { name }));
    expect(
      await screen.findByRole("button", { name: /Waiting/ })
    ).toBeDisabled();
    expect(signIn).toHaveBeenLastCalledWith(null, "me@gmail.com", "");
    expect(cancel).not.toHaveBeenCalled();
    unmount();
    expect(cancel).toHaveBeenCalledOnce();
    // It finished anyway, but another dialog may be open by now.
    await act(async () => finish(1));
    expect(onAdded).not.toHaveBeenCalled();
  });

  it("shows guessed servers for review and keeps the user's corrections", async () => {
    vi.spyOn(api, "suggestServerSettings").mockResolvedValue(guess);
    const add = vi.spyOn(api, "addAccount").mockResolvedValue(6);
    render(<AddAccountDialog onClose={vi.fn()} onAdded={vi.fn()} />);

    fill("me@example.org");
    const host = await screen.findByLabelText("Incoming (IMAP) address");
    expect(host).toHaveValue("imap.example.org");
    fireEvent.change(host, { target: { value: "mail.example.org" } });
    fill("me2@example.org");
    submit();
    await waitFor(() =>
      expect(add).toHaveBeenCalledWith(
        expect.objectContaining({
          email: "me2@example.org",
          imapHost: "mail.example.org",
          smtpHost: "smtp.example.org",
        })
      )
    );
  });
});
