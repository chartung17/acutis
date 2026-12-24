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

  const claimOf = (text: string, href = "https://evil.example/login") =>
    buildSanitizedEmailSrcDoc(`<a href="${href}">${text}</a>`, false, "light")
      .links[0].claimedHost;

  it("finds a false domain anywhere in the text of a link", () => {
    for (const text of [
      "Sign in at paypal.com now",
      "Sign in: https://www.paypal.com/verify?x=1",
      "»paypal.com«",
      "Secure–paypal.com–login",
      "Visit:paypal.com:443",
      "PAY<b>PAL</b>.COM<br>Sign in",
      "pay<span style='display:none'>x</span>pal.com",
      "pay&#8203;pal&shy;.com",
      "paypal．com",
      "evil.example or paypal.com",
      "https://evil.example@paypal.com/",
      "https://paypal.com/?next=https://evil.example",
      "https://paypal\u3002com/",
      "paypal\u3002com",
      "こちら\u3002paypal.com",
      "paypal.com:https://evil.example",
      "HTTPS:\\\\paypal.com",
    ]) {
      expect(claimOf(text), text).toBe("paypal.com");
    }
    for (const control of ["\u0001", "\u000b", "\u001f", "\u007f", "\u0085"]) {
      expect(claimOf(`https://paypal.com${control}`)).toBe("paypal.com");
      expect(claimOf(`pay${control}pal.com`)).toBe("paypal.com");
    }
    expect(claimOf("paypal.com\tis here")).toBe("paypal.com");
    expect(claimOf("https://intranet/login")).toBe("intranet");
    expect(claimOf("https://192.0.2.1/x")).toBe("192.0.2.1");
    expect(claimOf("pаypal.com")).toBe("xn--pypal-4ve.com");
  });

  it("doesn't flag the same site, file names or ordinary text", () => {
    for (const text of [
      "evil.example",
      "https://www.evil.example/a?next=paypal.com",
      "login.evil.example",
      "evil.example/?next=https://paypal.com",
      "こちら\u3002クリック",
      "https://",
      "Read report.pdf (1.5 MB), e.g. page 2...",
      "Unsubscribe you@mail.example",
    ]) {
      expect(claimOf(text), text).toBeNull();
    }
    expect(claimOf("example.org", "https://www2.example.org/x")).toBeNull();
    expect(claimOf("bücher.example", "https://xn--bcher-kva.example")).toBeNull();
  });

  it("checks who email links write to", () => {
    const evil = "mailto:evil@evil.example";
    expect(claimOf("help@bank.example", evil)).toBe("help@bank.example");
    expect(claimOf("Write to bank.example", evil)).toBe("bank.example");
    expect(claimOf("help@bank.example", "mailto:help@bank.example?bcc=evil@evil.example")).toBe(
      "help@bank.example"
    );
    for (const style of ["display:none", "color:transparent"]) {
      const hidden = `<span style="${style}"> evil@evil.example</span>`;
      expect(claimOf(`help@bank.example${hidden}`, evil)).toContain("help@bank.example");
    }
    expect(claimOf("a@bank.example, b@bank.example", "mailto:a@bank.example,b@bank.example")).toBeNull();
    expect(claimOf("Help@bank.example", "mailto:help@bank.example?subject=x")).toBeNull();
    expect(claimOf("Write to us", evil)).toBeNull();
    expect(claimOf("a@www.bank.example", "mailto:a@www.bank.example")).toBeNull();
    expect(claimOf("a@bank.example", "mailto:a@www.bank.example")).toBe("a@bank.example");
    expect(claimOf("a@bücher.example", "mailto:a@xn--bcher-kva.example")).toBeNull();
    expect(claimOf("a@bücher.example", "mailto:a@b%C3%BCcher.example")).toBeNull();
    expect(claimOf("a@bank.example", "mailto:a@bank.example?b%63c=evil@evil.example")).toBe(
      "a@bank.example"
    );
  });

  it("handles hostile styles and links quickly", () => {
    const started = performance.now();
    const css = `a:${"url(//".repeat(20_000)}`;
    const res = buildSanitizedEmailSrcDoc(
      `<p style="${css}">x</p><p style="opacity:${"0".repeat(50_000)}x">y</p>
       <a href="https://a.example">${"a".repeat(50_000)} ${".".repeat(50_000)}</a>`,
      false,
      "light"
    );
    expect(res.srcDoc).not.toContain("url(//");
    for (const word of [`https://${":".repeat(1900)}x`, `a${".".repeat(1900)}x`]) {
      claimOf(`${word} `.repeat(500));
    }
    expect(res.links[0].text.length).toBeLessThanOrEqual(200);
    expect(performance.now() - started).toBeLessThan(5000);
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
