import { render, screen } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";
import { type Session, SessionContext } from "../lib/session";
import { AccountMenu } from "./AccountMenu";

const session: Session = {
  user: { id: 1, username: "admin", role: "admin" },
  signOut: async () => {},
};

describe("AccountMenu", () => {
  it("includes the visible username in its accessible name", () => {
    render(() => (
      <SessionContext value={session}>
        <AccountMenu />
      </SessionContext>
    ));
    expect(screen.getByText("admin")).toBeVisible();
    expect(screen.getByRole("button", { name: "Account: admin" })).toBeInTheDocument();
  });

  it("keeps the icon-only compact button labelled Account", () => {
    render(() => (
      <SessionContext value={session}>
        <AccountMenu compact />
      </SessionContext>
    ));
    expect(screen.getByRole("button", { name: "Account" })).toBeInTheDocument();
  });
});
