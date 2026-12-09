import type { Node } from "../../../api/gen/Node";

/**
 * Whether this controller runs on `node` (D-166), as `Node::is_local` says: it is reached over
 * loopback on a port below 1024, where only the router's own root may listen.
 */
export function runsHere(node: Pick<Node, "host" | "port">): boolean {
  const host = node.host.toLowerCase();
  const loopback = host === "localhost" || host === "::1" || /^127(\.\d{1,3}){3}$/.test(host);
  return loopback && node.port < 1024;
}
