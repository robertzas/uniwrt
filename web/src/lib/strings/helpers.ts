/** Helpers the string modules share. */

/** "a", "a and b", "a, b and c". */
export function list(items: readonly string[]): string {
  return items.length < 2
    ? (items[0] ?? "")
    : `${items.slice(0, -1).join(", ")} and ${items.at(-1)}`;
}

/** The site's steering profiles (wifi.md, Steering & balancing: the thresholds of render's table). */
export const STEERING_PROFILES: Record<string, { label: string; text: string }> = {
  off: { label: "Off", text: "Clients choose their access point and band themselves." },
  conservative: {
    label: "Conservative",
    text: "Asks clients with a strong signal (above -60 dBm for 2 min) to move up a band. Nothing else.",
  },
  balanced: {
    label: "Balanced",
    text: "Band steering after 1 min above -63 dBm, and a client fading below -75 dBm is asked to an access point heard 8 dB stronger: disconnected 10 s later if it stays, so it reconnects there.",
  },
  aggressive: {
    label: "Aggressive",
    text: "Band steering after 30 s; clients below -72 dBm are asked to an access point heard 5 dB stronger, disconnected 10 s later if they stay. Refuses clients below -85 dBm and sheds them from channels over 75 % busy.",
  },
};

/** A label inside a sentence: its first letter lowercased, unless it starts an acronym (API). */
export const lowerFirst = (label: string) =>
  label.replace(/^[A-Z](?![A-Z])/, (c) => c.toLowerCase());

export const profileLabel = (profile: string) => STEERING_PROFILES[profile]?.label ?? profile;
