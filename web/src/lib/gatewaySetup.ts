import type { NodeSummary } from "../api/gen/NodeSummary";
import type { ConfigState } from "./config";

/**
 * Whether the gateway still waits for its setup (D-159): none is adopted yet, or no apply has
 * reached the one that is (adopted later, a new device's adoption, or observed). The setup
 * wizard is offered while it does; a gateway is not taken for one before `config` is read.
 */
export function gatewaySetupPending(
  nodes: readonly NodeSummary[],
  config: Pick<ConfigState, "applied" | "ready">,
): boolean {
  const gateway = nodes.find((node) => node.role === "gateway");
  if (gateway === undefined) return true;
  return config.ready && config.applied[gateway.id] === undefined;
}
