import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import userEvent from "@testing-library/user-event";
import { createSignal } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type Column, Table } from "./Table";

interface Node {
  id: string;
  name: string;
  clients: number;
}

const columns: Column<Node>[] = [
  { id: "name", header: "Name", cell: (n) => n.name },
  { id: "clients", header: "Clients", cell: (n) => n.clients, align: "end" },
];
const nodes = (count: number): Node[] =>
  Array.from({ length: count }, (_, i) => ({ id: `n${i}`, name: `ap-${i}`, clients: i }));

describe("Table", () => {
  it("renders a header and a row per item", () => {
    render(() => <Table label="Devices" columns={columns} rows={nodes(3)} rowKey={(n) => n.id} />);
    const table = screen.getByRole("table", { name: "Devices" });
    expect(
      within(table)
        .getAllByRole("columnheader")
        .map((h) => h.textContent),
    ).toEqual(["Name", "Clients"]);
    expect(within(table).getAllByRole("row")).toHaveLength(4);
    expect(table).toHaveAttribute("aria-rowcount", "4");
    expect(
      within(table)
        .getAllByRole("row")
        .map((row) => row.getAttribute("aria-rowindex")),
    ).toEqual(["1", "2", "3", "4"]);
    expect(within(table).getAllByRole("columnheader")[1]).toHaveClass("text-right");
  });

  it("shows the empty state without rows", () => {
    render(() => (
      <Table label="Devices" columns={columns} rows={[]} rowKey={(n) => n.id} empty="No devices" />
    ));
    expect(screen.getByText("No devices")).toBeInTheDocument();
    expect(screen.getByRole("table", { name: "Devices" })).toHaveAttribute("aria-rowcount", "2");
    expect(screen.getByText("No devices").closest("tr")).toHaveAttribute("aria-rowindex", "2");
  });

  it("activates rows by click and by keyboard", async () => {
    const user = userEvent.setup();
    const onRowClick = vi.fn();
    render(() => (
      <Table
        label="Devices"
        columns={columns}
        rows={nodes(2)}
        rowKey={(n) => n.id}
        onRowClick={onRowClick}
      />
    ));
    const [, first, second] = screen.getAllByRole("row");
    await user.click(first as HTMLElement);
    expect(onRowClick).toHaveBeenLastCalledWith(expect.objectContaining({ id: "n0" }));
    (second as HTMLElement).focus();
    await user.keyboard("{Enter}");
    expect(onRowClick).toHaveBeenLastCalledWith(expect.objectContaining({ id: "n1" }));
  });

  it("keeps rows clickable without making them tab stops when a cell holds the control", async () => {
    const user = userEvent.setup();
    const onRowClick = vi.fn();
    render(() => (
      <Table
        label="Devices"
        columns={[
          { id: "name", header: "Name", cell: (n) => <button type="button">{n.name}</button> },
          columns[1] as Column<Node>,
        ]}
        rows={nodes(2)}
        rowKey={(n) => n.id}
        onRowClick={onRowClick}
        rowFocusable={false}
      />
    ));
    const rows = screen.getAllByRole("row").slice(1);
    expect(rows[0]).not.toHaveAttribute("tabindex");
    expect(
      within(rows[0] as HTMLElement).getByRole("button", { name: "ap-0" }),
    ).toBeInTheDocument();
    await user.click(rows[1] as HTMLElement);
    expect(onRowClick).toHaveBeenLastCalledWith(expect.objectContaining({ id: "n1" }));
  });

  it("gives rows a real link in the primary cell when they navigate", () => {
    render(() => (
      <Table
        label="Devices"
        columns={columns}
        rows={nodes(2)}
        rowKey={(n) => n.id}
        rowHref={(n) => `/devices/${n.id}`}
      />
    ));
    const links = screen.getAllByRole("link");
    expect(links.map((link) => link.getAttribute("href"))).toEqual(["/devices/n0", "/devices/n1"]);
    expect(links[0]).toHaveClass("after:absolute");
    const rows = screen.getAllByRole("row").slice(1);
    expect(rows[0]).not.toHaveAttribute("tabindex");
    expect(rows[0]).toHaveClass("focus-within:outline-2");
  });

  it("keeps rows in place when the data updates", () => {
    const [rows, setRows] = createSignal(nodes(2));
    render(() => <Table label="Devices" columns={columns} rows={rows()} rowKey={(n) => n.id} />);
    const before = screen.getAllByRole("row")[1];
    setRows((r) => [...r, { id: "n9", name: "ap-9", clients: 9 }]);
    return Promise.resolve().then(() => {
      expect(screen.getAllByRole("row")).toHaveLength(4);
      expect(screen.getAllByRole("row")[1]).toBe(before);
    });
  });

  it("sorts by a sortable column's header, each way", async () => {
    const user = userEvent.setup();
    const sortable: Column<Node>[] = [
      { ...columns[0], sort: (a, b) => a.name.localeCompare(b.name) } as Column<Node>,
      { ...columns[1], sort: (a, b) => a.clients - b.clients } as Column<Node>,
    ];
    const rows = [
      { id: "a", name: "ap-b", clients: 1 },
      { id: "b", name: "ap-a", clients: 3 },
      { id: "c", name: "ap-c", clients: 2 },
    ];
    render(() => (
      <Table
        label="Devices"
        columns={sortable}
        rows={rows}
        rowKey={(n) => n.id}
        sortBy={{ column: "clients", desc: true }}
      />
    ));
    const names = () =>
      screen
        .getAllByRole("row")
        .slice(1)
        .map((row) => row.firstElementChild?.textContent);
    const [name, clients] = screen.getAllByRole("columnheader");
    expect(clients).toHaveAttribute("aria-sort", "descending");
    expect(name).toHaveAttribute("aria-sort", "none");
    expect(names()).toEqual(["ap-a", "ap-c", "ap-b"]);
    await user.click(screen.getByRole("button", { name: "Name" }));
    expect(name).toHaveAttribute("aria-sort", "ascending");
    expect(names()).toEqual(["ap-a", "ap-b", "ap-c"]);
    await user.click(screen.getByRole("button", { name: "Name" }));
    expect(name).toHaveAttribute("aria-sort", "descending");
    expect(names()).toEqual(["ap-c", "ap-b", "ap-a"]);
  });

  it("lays each row out as a card at phone width (D-148)", () => {
    const placed: Column<Node>[] = [
      { id: "name", header: "Name", cell: (n) => n.name },
      { id: "status", header: "Status", cell: () => "Online", card: "aside" },
      { id: "clients", header: "Clients", cell: (n) => n.clients, align: "end" },
      { id: "cpu", header: "CPU", cell: () => "5 %", card: "hide" },
    ];
    render(() => <Table label="Devices" columns={placed} rows={nodes(1)} rowKey={(n) => n.id} />);
    const [name, status, clients, cpu] = screen.getAllByRole("cell");
    expect(name).toHaveClass("max-md:col-start-1", "max-md:row-start-1");
    expect(name).not.toHaveClass("max-md:col-span-2");
    expect(status).toHaveClass("max-md:col-start-2", "max-md:row-start-1");
    expect(clients).toHaveClass("max-md:col-span-2", "max-md:flex");
    expect(clients).toHaveAttribute("data-label", "Clients");
    expect(cpu).toHaveClass("max-md:hidden");
    // Nothing sorts, so the header row has nothing to show on a phone.
    expect(screen.getAllByRole("rowgroup")[0]).toHaveClass("max-md:sr-only");
  });

  it("titles the card with the named column, spanning the row without an aside", () => {
    const titled: Column<Node>[] = [
      {
        id: "clients",
        header: "Clients",
        cell: (n) => n.clients,
        sort: (a, b) => a.clients - b.clients,
      },
      { id: "name", header: "Name", cell: (n) => n.name, card: "title" },
    ];
    render(() => <Table label="Devices" columns={titled} rows={nodes(1)} rowKey={(n) => n.id} />);
    const [clients, name] = screen.getAllByRole("cell");
    expect(name).toHaveClass("max-md:row-start-1", "max-md:col-span-2");
    expect(clients).toHaveClass("max-md:flex");
    // The sortable column's header stays on a phone, as a sort control; the other is for readers.
    const [byClients, byName] = screen.getAllByRole("columnheader");
    expect(byClients).not.toHaveClass("max-md:sr-only");
    expect(byName).toHaveClass("max-md:sr-only");
    expect(screen.getAllByRole("rowgroup")[0]).toHaveClass("max-md:block");
  });

  describe("virtualized", () => {
    // jsdom has no layout: give the scroll container a 400 px viewport.
    beforeEach(() => {
      vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(400);
      vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(800);
      // The virtualizer measures rendered rows: jsdom reports no layout, so give them their height.
      vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(36);
    });
    afterEach(() => vi.restoreAllMocks());

    it("renders only the rows in view above the threshold", async () => {
      render(() => (
        <Table
          label="Clients"
          columns={columns}
          rows={nodes(1000)}
          rowKey={(n) => n.id}
          virtualizeAbove={200}
        />
      ));
      await waitFor(() => expect(screen.getAllByRole("row").length).toBeGreaterThan(1));
      const rendered = screen.getAllByRole("row").length;
      expect(rendered).toBeLessThan(100);
      expect(screen.getByText("ap-0")).toBeInTheDocument();
      expect(screen.queryByText("ap-999")).not.toBeInTheDocument();
    });

    it("exposes the row count and indexes, and scrolls by keyboard to the rows off screen", async () => {
      render(() => (
        <Table label="Clients" columns={columns} rows={nodes(1000)} rowKey={(n) => n.id} />
      ));
      await waitFor(() => expect(screen.getAllByRole("row").length).toBeGreaterThan(1));
      const table = screen.getByRole("table", { name: "Clients" });
      expect(table).toHaveAttribute("aria-rowcount", "1001");
      const first = screen.getByText("ap-0").closest("tr") as HTMLElement;
      expect(first).toHaveAttribute("aria-rowindex", "2");

      const scroller = screen.getByRole("region", { name: "Clients" });
      expect(scroller).toHaveAttribute("tabindex", "0");
      const hint = document.getElementById(scroller.getAttribute("aria-describedby") ?? "");
      expect(hint).toHaveTextContent(/Page Up/);
      scroller.focus();

      fireEvent.keyDown(scroller, { key: "PageDown" });
      expect(scroller.scrollTop).toBeGreaterThan(0);
      fireEvent.keyDown(scroller, { key: "PageUp" });
      expect(scroller.scrollTop).toBe(0);
      fireEvent.keyDown(scroller, { key: "ArrowDown" });
      expect(scroller.scrollTop).toBeGreaterThan(0);
      fireEvent.keyDown(scroller, { key: "ArrowUp" });
      expect(scroller.scrollTop).toBe(0);
      fireEvent.keyDown(scroller, { key: "End" });
      await waitFor(() => expect(screen.getByText("ap-999")).toBeInTheDocument());
      expect(screen.getByText("ap-999").closest("tr")).toHaveAttribute("aria-rowindex", "1001");
      fireEvent.keyDown(scroller, { key: "Home" });
      await waitFor(() => expect(screen.getByText("ap-0")).toBeInTheDocument());
    });

    it("offers a plain fallback for browsing every row", async () => {
      const user = userEvent.setup();
      render(() => (
        <Table label="Clients" columns={columns} rows={nodes(250)} rowKey={(n) => n.id} />
      ));
      await waitFor(() => expect(screen.getAllByRole("row").length).toBeGreaterThan(1));
      expect(screen.getAllByRole("row").length).toBeLessThan(100);
      await user.click(screen.getByRole("button", { name: "Show all 250 rows" }));
      expect(screen.getAllByRole("row")).toHaveLength(251);
      expect(screen.getByText("ap-249")).toBeInTheDocument();
      expect(screen.queryByRole("region", { name: "Clients" })).toBeNull();
      await user.click(screen.getByRole("button", { name: "Show fewer rows" }));
      expect(screen.getAllByRole("row").length).toBeLessThan(100);
    });
  });
});
