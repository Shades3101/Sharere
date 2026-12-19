// Text helpers shared by the store and the components.

export function size(b: number) {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let v = b, i = 0;
  while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
  return i === 0 ? `${b} B` : `${v.toFixed(v < 10 ? 1 : 0)} ${u[i]}`;
}

export function duration(s: number) {
  if (!isFinite(s) || s < 0) return "";
  if (s < 60) return `${Math.max(1, Math.round(s))} s`;
  if (s < 3600) return `${Math.round(s / 60)} min`;
  return `${(s / 3600).toFixed(1)} h`;
}

export function newId() {
  const b = new Uint8Array(16);
  crypto.getRandomValues(b);
  return [...b].map((x) => x.toString(16).padStart(2, "0")).join("");
}

export const baseName = (p: string) => p.split(/[\\/]/).filter(Boolean).pop() || p;

const OS_NAME: Record<string, string> = { macos: "Mac", windows: "Windows", linux: "Linux" };
export const osName = (os?: string) => (os && OS_NAME[os]) || os || "";

export function errText(e: unknown) {
  return typeof e === "string" ? e : (e as Error | undefined)?.message || String(e);
}

export function describe(t: { files?: number; folders?: number; names?: string[]; has_text?: boolean }) {
  const files = t.files || 0, folders = t.folders || 0, names = t.names || [];
  if (files === 0 && folders === 0) return t.has_text ? "a message" : "nothing";
  if (names.length === 1) {
    if (files === 1 && folders === 0) return `“${names[0]}”`;
    return files ? `“${names[0]}” (${files} file${files === 1 ? "" : "s"})` : `the folder “${names[0]}”`;
  }
  const shown = names.slice(0, 2).join(", ");
  const what = files ? `${files} file${files === 1 ? "" : "s"}` : `${folders} folders`;
  return `${what}${shown ? ` (${shown}${names.length > 2 ? ", …" : ""})` : ""}`;
}

type Reason = Record<string, any> | null;

/** The same sentences as `sharere_core::slow::explain`. */
function explainSlow(reason: Reason, device: string | null) {
  const [kind, v] = Object.entries(reason || {})[0] || [];
  const rate = (kb: number) => (kb >= 1000 ? `${(kb / 1000).toFixed(1)} MB/s` : `${kb} KB/s`);
  switch (kind) {
    case "other_traffic":
      return device
        ? `Other apps on ${device} are using the network (${rate(v.kb_per_s)}). Pausing big downloads, uploads or torrents there speeds this up.`
        : `Other apps on this computer are using the network (${rate(v.kb_per_s)}). Pausing big downloads, uploads or torrents speeds this up.`;
    case "weak_wifi":
      return device
        ? `${device}'s Wi-Fi link is slow (${v.link_mbps} Mbit/s). Moving it closer to the router, or using a network cable, speeds this up.`
        : `This computer's Wi-Fi link is slow (${v.link_mbps} Mbit/s). Moving closer to the router, or using a network cable, speeds this up.`;
    case "congested":
      return `The network is slow to respond (delays of ${v.delay_ms} ms): another device or app may be using it heavily.`;
    default:
      return "";
  }
}

/** Why a running transfer is slow, from both ends; "" when it isn't. */
export function slowText(t: { status: string; reconnecting?: boolean; peer_name: string; slow?: { here: Reason; there: Reason } | null; path?: string }) {
  const s = t.slow;
  if (t.status !== "active" || t.reconnecting) return "";
  const lines: string[] = [];
  // Honest expectations: relays are shared servers far away.
  if (t.path === "relay") lines.push("Going through a relay server, so this is slower than on the same network (often a few MB/s or less).");
  if (!s) return lines.join(" ");
  const kind = (r: Reason) => r && Object.keys(r)[0];
  if (s.there) lines.push(explainSlow(s.there, t.peer_name));
  // The same congestion seen from both ends: say it once.
  if (s.here && kind(s.here) !== kind(s.there)) lines.push(explainSlow(s.here, null));
  return lines.join(" ");
}

export function speedOf(samples: [number, number][]) {
  if (samples.length < 2) return 0;
  const [t0, b0] = samples[0];
  const [t1, b1] = samples[samples.length - 1];
  return t1 > t0 ? ((b1 - b0) / (t1 - t0)) * 1000 : 0;
}
