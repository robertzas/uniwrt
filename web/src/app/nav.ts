import {
  Activity,
  BellRing,
  ChartLine,
  CircleArrowUp,
  Globe,
  GlobeLock,
  Laptop,
  Layers,
  LayoutDashboard,
  Map as MapIcon,
  Network,
  RadioTower,
  Router,
  ScrollText,
  Settings,
  ShieldCheck,
  Siren,
  Wifi,
} from "lucide";
import { isHelpPath } from "../lib/help";
import * as strings from "../lib/strings";
import type { IconNode } from "../ui/Icon";

export interface NavItem {
  readonly path: string;
  readonly label: string;
  readonly description: string;
  readonly icon: IconNode;
}

export interface NavGroup {
  readonly label: string;
  readonly icon: IconNode;
  readonly items: readonly NavItem[];
}

export type NavEntry = NavItem | NavGroup;

const s = strings.nav;

/** The sidebar, in the order of the information architecture (ui.md). */
export const nav: readonly NavEntry[] = [
  { path: "/", ...s.dashboard, icon: LayoutDashboard },
  { path: "/topology", ...s.topology, icon: Network },
  { path: "/devices", ...s.devices, icon: Router },
  { path: "/clients", ...s.clients, icon: Laptop },
  { path: "/wifi", ...s.wifi, icon: Wifi },
  { path: "/networks", ...s.networks, icon: Layers },
  { path: "/internet", ...s.internet, icon: Globe },
  { path: "/security", ...s.security, icon: ShieldCheck },
  { path: "/vpn", ...s.vpn, icon: GlobeLock },
  {
    ...s.insights,
    icon: ChartLine,
    items: [
      { path: "/insights/logs", ...s.logs, icon: ScrollText },
      { path: "/insights/events", ...s.events, icon: BellRing },
      { path: "/insights/alerts", ...s.alerts, icon: Siren },
      { path: "/insights/metrics", ...s.metrics, icon: Activity },
      { path: "/insights/rf", ...s.rf, icon: RadioTower },
      { path: "/insights/floor-plans", ...s.floorPlans, icon: MapIcon },
    ],
  },
  { path: "/updates", ...s.updates, icon: CircleArrowUp },
  { path: "/settings", ...s.settings, icon: Settings },
];

export function isGroup(entry: NavEntry): entry is NavGroup {
  return "items" in entry;
}

/** Every page in the sidebar, groups flattened. */
export const navItems: readonly NavItem[] = nav.flatMap((entry) =>
  isGroup(entry) ? entry.items : [entry],
);

/** The page a path belongs to: its own, or the section it is under (`/devices/3` → Devices). */
export function findNavItem(pathname: string): NavItem | undefined {
  const path = pathname.length > 1 ? pathname.replace(/\/+$/, "") : pathname;
  return (
    navItems.find((item) => item.path === path) ??
    navItems.find((item) => item.path !== "/" && path.startsWith(`${item.path}/`))
  );
}

/** Pages outside the sidebar, by path. */
const otherPages: Readonly<Record<string, string>> = { "/changes": strings.changes.title };

/** The top bar's title for a path: its page's or section's label, if it has one. */
export function pageTitle(pathname: string): string | undefined {
  const path = pathname.length > 1 ? pathname.replace(/\/+$/, "") : pathname;
  if (isHelpPath(path)) return strings.help.center;
  return findNavItem(path)?.label ?? otherPages[path];
}
