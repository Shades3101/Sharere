import { useRef } from "react";
import { ArrowDownIcon, ArrowUpIcon, CheckIcon, XIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { describe, duration, size, slowText, speedOf } from "@/lib/format";
import { cancelTransfer, clearFinished, retry, reveal, state, useStore, type Transfer } from "@/lib/store";
import { Section } from "./Section";

export function Activity() {
  const s = useStore();
  // Newest first.
  const list = [...s.transfers.values()].reverse();
  if (!list.length) return null;
  return (
    <Section
      title="Activity"
      action={<Button variant="link" size="sm" className="h-auto p-0" onClick={clearFinished}>Clear finished</Button>}
    >
      <div className="flex flex-col gap-2">
        {list.map((t) => <TransferRow key={t.id} t={t} />)}
      </div>
    </Section>
  );
}

const BAD = ["failed", "declined", "cancelled"];

/** What the row says under its title. */
function subText(t: Transfer, sending: boolean, textOnly: boolean) {
  if (t.status === "active") {
    const sp = speedOf(t.samples);
    const left = sp > 0 ? (t.total_bytes - t.done) / sp : NaN;
    return t.reconnecting ? `${size(t.done)} of ${size(t.total_bytes)} · Connection lost, reconnecting…`
      : t.done === 0 && sending ? (t.path === "relay" ? "Looking for a direct connection…" : "Waiting for the other device…")
      : textOnly ? "Sending…"
      : `${size(t.done)} of ${size(t.total_bytes)}${sp > 0 ? ` · ${size(sp)}/s · ${duration(left)} left` : ""}`;
  }
  if (t.status === "done") {
    return textOnly ? (sending ? "Sent" : (t.copied === false ? "Received" : "Copied to your clipboard"))
      : `${sending ? "Sent" : "Received"} · ${size(t.total_bytes)}`;
  }
  return t.message;
}

function TransferRow({ t }: { t: Transfer }) {
  const sending = t.direction === "send";
  const bad = BAD.includes(t.status);
  const done = t.status === "done";
  const paused = t.status === "interrupted";
  const textOnly = (t.files || 0) === 0 && (t.folders || 0) === 0 && t.has_text;
  const pct = t.total_bytes ? Math.min(100, (t.done / t.total_bytes) * 100) : (done ? 100 : 0);
  const showBar = (t.status === "active" || paused) && !textOnly;
  const pill = t.status === "active"
    ? (t.reconnecting ? "Reconnecting" : t.done === 0 && sending ? (t.path === "relay" ? "Connecting" : "Waiting") : textOnly ? "Sending" : `${Math.floor(pct)}%`)
    : { done: sending ? "Sent" : "Received", failed: "Failed", declined: "Declined", cancelled: "Cancelled", interrupted: "Paused" }[t.status] ?? "";
  const why = slowText(t);
  const Icon = done ? CheckIcon : bad ? XIcon : sending ? ArrowUpIcon : ArrowDownIcon;
  const canRetry = t.status === "failed" && sending && state.sendPaths.has(t.id);

  return (
    <div
      data-transfer-id={t.id}
      className={cn(
        "flex items-center gap-3 rounded-xl border bg-card px-3.5 py-3 shadow-xs",
        bad && "border-destructive/35 bg-destructive/5",
      )}
    >
      <span
        className={cn(
          "grid size-10 flex-none place-items-center rounded-xl",
          done ? "bg-success/15 text-success"
            : bad ? "bg-destructive/15 text-destructive"
            : sending ? "bg-primary/10 text-primary" : "bg-success/15 text-success",
        )}
      >
        <Icon className="size-5" />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex min-w-0 items-center gap-2">
          <div className="truncate font-semibold">
            {sending ? `${describe(t)} → ${t.peer_name}` : `${describe(t)} from ${t.peer_name}`}
          </div>
          {pill && (
            <span
              className={cn(
                "flex-none rounded-full px-2 py-px text-[11px] font-semibold tabular-nums",
                done ? "bg-success/15 text-success"
                  : bad ? "bg-destructive/15 text-destructive"
                  : paused ? "bg-warning/15 text-warning"
                  : "bg-primary/10 text-primary",
              )}
            >
              {pill}
            </span>
          )}
        </div>
        <div data-part="sub" className={cn("text-xs tabular-nums text-muted-foreground", bad ? "text-destructive" : "truncate")}>
          {subText(t, sending, textOnly)}
        </div>
        {showBar && (
          <div className="mt-2 h-1.5 overflow-hidden rounded-full bg-muted">
            <div
              className={cn(
                "h-full rounded-full transition-[width] duration-150 ease-linear",
                paused ? "bg-warning" : "bg-linear-90 from-primary to-brand-2",
              )}
              style={{ width: `${pct}%` }}
            />
          </div>
        )}
        {why && <div role="status" data-part="why" className="mt-1.5 text-xs text-warning">{why}</div>}
      </div>
      <div className="flex flex-none gap-1.5" data-part="actions">
        {t.status === "active" && <CancelButton id={t.id} />}
        {done && !sending && t.savedTo.length > 0 && (
          <Button variant="outline" size="sm" onClick={() => reveal(t.savedTo[0])}>Show in folder</Button>
        )}
        {canRetry && <Button variant="outline" size="sm" onClick={() => retry(t)}>Try again</Button>}
      </div>
    </div>
  );
}

/** Appears where "Try again" was: ignores the second click of a
 *  double-click, which would cancel the retry at once. */
function CancelButton({ id }: { id: string }) {
  const shownAt = useRef(performance.now());
  return (
    <Button
      variant="outline"
      size="sm"
      onClick={() => { if (performance.now() - shownAt.current >= 600) cancelTransfer(id); }}
    >
      Cancel
    </Button>
  );
}
