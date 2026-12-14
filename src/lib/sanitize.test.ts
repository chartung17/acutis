import { describe, expect, it } from "vitest";
import {
  buildSanitizedEmailSrcDoc,
  isAllowedExternalUrl,
  sanitizeSnippetHtml,
} from "./sanitize";

describe("isAllowedExternalUrl", () => {
  it("allows only http, https, and mailto schemes", () => {
    expect(isAllowedExternalUrl("https://acutis.dev")).toBe(true);
    expect(isAllowedExternalUrl("http://example.com")).toBe(true);
    expect(isAllowedExternalUrl("mailto:alex@acutis.dev")).toBe(true);

    expect(isAllowedExternalUrl("javascript:alert(1)")).toBe(false);
    expect(isAllowedExternalUrl("file:///etc/passwd")).toBe(false);
    expect(isAllowedExternalUrl("data:text/html,<b>hi</b>")).toBe(false);
    expect(isAllowedExternalUrl("vbscript:msgbox(1)")).toBe(false);
  });
});

describe("buildSanitizedEmailSrcDoc", () => {
  it("strips scripts, iframes, stylesheets, links, media, and inline event handlers", () => {
    const dirty = `
      <div>
        <link rel="stylesheet" href="https://tracker.example/style.css" />
        <style>@import url('https://tracker.example/font.css');</style>
        <script>alert("xss")</script>
        <iframe src="https://evil.example"></iframe>
        <object data="https://evil.example/exploit.swf"></object>
        <p onclick="steal()">Hello</p>
        <a href="https://acutis.dev">Acutis</a>
        <a href="https:example.com/accept">Accept</a>
        <a href="javascript:alert(1)">Bad Link</a>
      </div>
    `;
    const { srcDoc, links } = buildSanitizedEmailSrcDoc(dirty, false, "light");

    expect(srcDoc).not.toContain("<script");
    expect(srcDoc).not.toContain("<iframe");
    expect(srcDoc).not.toContain("<object");
    expect(srcDoc).not.toContain("tracker.example");
    expect(srcDoc).not.toContain("onclick");
    expect(srcDoc).not.toContain("javascript:");
    expect(srcDoc).toContain("Hello");
    expect(srcDoc).not.toMatch(/\shref=/);
    expect(srcDoc).toContain('data-safe-href="https://acutis.dev/"');
    expect(srcDoc).toContain("font-src 'none'");
    expect(srcDoc).toContain("object-src 'none'");
    expect(links).toHaveLength(2);
    expect(links[0].href).toBe("https://acutis.dev/");
    expect(links[0].isSpoofed).toBe(false);
    expect(links[1].href).toBe("https://example.com/accept");
    expect(links[1].text).toBe("Accept");
  });

  it("blocks remote images, protocol-relative URLs, and CSS background URLs by default", () => {
    const html = `
      <div style="background-image: url('https://tracker.example/pixel.gif')">
        <img src="https://cdn.example/banner.png" alt="Banner" />
        <img src="//cdn.example/proto-relative.png" alt="Relative" />
        <img src="http://tracker.example/open.gif" alt="Pixel" />
        <img src="data:image/png;base64,AAAA" alt="Inline" />
      </div>
    `;

    const blocked = buildSanitizedEmailSrcDoc(html, false, "light");
    expect(blocked.blockedImageCount).toBe(4);
    expect(blocked.srcDoc).not.toContain("https://cdn.example/banner.png");
    expect(blocked.srcDoc).not.toContain("//cdn.example/proto-relative.png");
    expect(blocked.srcDoc).not.toContain("http://tracker.example/open.gif");
    expect(blocked.srcDoc).not.toContain("https://tracker.example/pixel.gif");
    expect(blocked.srcDoc).toContain("data:image/png;base64,AAAA");
    expect(blocked.srcDoc).toContain("img-src data:;");

    const allowed = buildSanitizedEmailSrcDoc(html, true, "light");
    expect(allowed.blockedImageCount).toBe(0);
    expect(allowed.srcDoc).toContain("https://cdn.example/banner.png");
    expect(allowed.srcDoc).toContain("img-src https: http: data: blob:;");
  });

  it("flags spoofed links whose visible domain mismatches the href host (even when deduplicated)", () => {
    const html = `
      <p><a href="https://evil-phish.example/login">Read more</a></p>
      <p>Verify at <a href="https://evil-phish.example/login">https://paypal.com/verify</a></p>
      <p>Normal <a href="https://github.com/chartung17/acutis">GitHub Repo</a></p>
    `;

    const res = buildSanitizedEmailSrcDoc(html, false, "light");
    expect(res.links).toHaveLength(2);
    expect(res.links[0].isSpoofed).toBe(true);
    expect(res.links[0].claimedHost).toBe("paypal.com");
    expect(res.links[0].host).toBe("evil-phish.example");
    expect(res.srcDoc).toContain("links to evil-phish.example");
    expect(res.links[1].isSpoofed).toBe(false);
  });

  it("injects light or dark theme styles per effectiveTheme", () => {
    const light = buildSanitizedEmailSrcDoc("<p>Hi</p>", false, "light");
    const dark = buildSanitizedEmailSrcDoc("<p>Hi</p>", false, "dark");

    expect(light.srcDoc).toContain("color-scheme: light;");
    expect(dark.srcDoc).toContain("color-scheme: dark;");
  });
});

describe("sanitizeSnippetHtml", () => {
  it("preserves Tantivy <b> highlight tags and strips everything else", () => {
    const raw = `Q4 <b>Infrastructure</b> <script>bad()</script><img src=x onerror=1>`;
    expect(sanitizeSnippetHtml(raw)).toBe("Q4 <b>Infrastructure</b> ");
  });
});
