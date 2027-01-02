import { cleanup, render, screen } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";
import { ImageRow } from "./ImageBuild";

const image = (url: string) => ({
  name: "openwrt-sysupgrade.bin",
  kind: "sysupgrade",
  sha256: "ab".repeat(32),
  url,
});

describe("ImageRow", () => {
  it("links HTTPS and HTTP downloads", () => {
    render(() => <ImageRow image={image("https://downloads.example/image.bin")} size="12 KB" />);
    const link = screen.getByRole("link", { name: "Download Sysupgrade image" });
    expect(link).toHaveAttribute("href", "https://downloads.example/image.bin");
    cleanup();
    render(() => <ImageRow image={image("http://192.168.1.1/image.bin")} size="12 KB" />);
    expect(screen.getByRole("link", { name: "Download Sysupgrade image" })).toHaveAttribute(
      "href",
      "http://192.168.1.1/image.bin",
    );
  });

  it("renders no link for other URL schemes or malformed URLs", () => {
    for (const url of [
      "javascript:alert(1)",
      "data:text/html,<script>alert(1)</script>",
      "file:///etc/passwd",
      "not a url",
    ]) {
      render(() => <ImageRow image={image(url)} size="12 KB" />);
      expect(screen.queryByRole("link")).toBeNull();
      expect(screen.getByText("Download unavailable")).toBeInTheDocument();
      cleanup();
    }
  });
});
