import { describe, expect, it } from "vitest";
import { replyRecipients, splitAddresses } from "./compose";

const msg = {
  fromAddr: "sam@example.com",
  replyTo: "",
  toAddrs: '"Doe, Jo" <jo@example.com>, Me@example.org',
  ccAddrs: "cc@example.com, SAM@example.com, me@example.org",
};
const own = ["me@example.org"];

describe("reply recipients", () => {
  it("splits only on separating commas", () => {
    expect(splitAddresses('"Doe, \\"Jo\\"" <jo@example.com>, b@example.com, ')).toEqual([
      '"Doe, \\"Jo\\"" <jo@example.com>',
      "b@example.com",
    ]);
  });

  it("replies to the sender, or to Reply-To when there is one", () => {
    expect(replyRecipients(msg, own, false)).toEqual({ to: "sam@example.com", cc: "" });
    expect(
      replyRecipients({ ...msg, replyTo: "List <list@example.com>" }, own, false).to
    ).toBe("List <list@example.com>");
  });

  it("replies to everyone else once", () => {
    expect(replyRecipients(msg, own, true)).toEqual({
      to: 'sam@example.com, "Doe, Jo" <jo@example.com>',
      cc: "cc@example.com",
    });
  });

  it("continues one's own message with its recipients", () => {
    expect(replyRecipients({ ...msg, fromAddr: "me@example.org" }, own, false).to).toBe(
      '"Doe, Jo" <jo@example.com>'
    );
    expect(
      replyRecipients(
        { fromAddr: "me@example.org", replyTo: "", toAddrs: "me@example.org", ccAddrs: "" },
        own,
        false
      ).to
    ).toBe("me@example.org");
  });
});
