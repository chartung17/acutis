import { describe, expect, it } from "vitest";
import { formatBytes, formatCompactDate } from "./format";

describe("formatBytes", () => {
  it("formats bytes, kilobytes, and megabytes", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(14_336)).toBe("14 KB");
    expect(formatBytes(2_621_440)).toBe("2.5 MB");
  });
});

describe("formatCompactDate", () => {
  it("includes year for dates from previous years", () => {
    const oldTs = Math.floor(Date.UTC(2023, 4, 15, 12, 0, 0) / 1000);
    expect(formatCompactDate(oldTs)).toContain("2023");
  });

  it("formats today as a time string", () => {
    const nowTs = Math.floor(Date.now() / 1000);
    expect(formatCompactDate(nowTs)).toMatch(/\d{1,2}:\d{2}/);
  });
});
