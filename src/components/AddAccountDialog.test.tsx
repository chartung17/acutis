import { fireEvent, render, screen, waitFor } from "@testing-library/react";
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
