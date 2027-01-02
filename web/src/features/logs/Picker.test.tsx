import { render, screen } from "@solidjs/testing-library";
import userEvent from "@testing-library/user-event";
import { Terminal } from "lucide";
import { describe, expect, it } from "vitest";
import { Picker } from "./Picker";

describe("Picker", () => {
  it("keeps a visible focus ring on its search input", async () => {
    const user = userEvent.setup();
    render(() => (
      <Picker
        label="Sources"
        all="All sources"
        icon={Terminal}
        groups={[
          {
            label: "Programs",
            options: [{ value: "netifd", label: "netifd" }],
          },
        ]}
        selected={[]}
        onChange={() => {}}
      />
    ));
    await user.click(screen.getByRole("button", { name: /Sources/ }));
    const search = await screen.findByRole("searchbox", { name: "Filter sources" });
    expect(search).toHaveClass("focus-visible:outline-2");
    expect(search).toHaveClass("focus-visible:outline-accent");
    expect(search.className.split(" ")).not.toContain("outline-none");
  });
});
