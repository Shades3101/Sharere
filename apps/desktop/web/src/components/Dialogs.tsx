import { useEffect, useRef, useState } from "react";
import { LaptopIcon, Loader2Icon } from "lucide-react";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription,
  AlertDialogFooter, AlertDialogHeader, AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { describe, size } from "@/lib/format";
import {
  answerIncoming, cancelPair, chooseTarget, closeChooser, closeRemove, closeText, confirmPair, copyText,
  removeApp, saveName, setPairOwn, useStore,
} from "@/lib/store";

export function PairDialog() {
  const { pair: p } = useStore();
  const text = p && {
    connecting: `Contacting ${p.name}…`,
    confirm: `Check that ${p.name} shows the same code, then confirm on both devices.`,
    waiting: `Waiting for ${p.name} to confirm…`,
    error: p.error || "Pairing didn't complete.",
  }[p.phase];
  return (
    <Dialog open={!!p} onOpenChange={(open) => { if (!open) cancelPair(); }}>
      <DialogContent showCloseButton={false} data-dialog="pair" onInteractOutside={(e) => e.preventDefault()}>
        <DialogHeader>
          <DialogTitle>Pair with {p?.name}</DialogTitle>
          <DialogDescription className="flex items-center gap-2">
            {(p?.phase === "connecting" || p?.phase === "waiting") && <Loader2Icon className="size-4 animate-spin" />}
            {text}
          </DialogDescription>
        </DialogHeader>
        {p?.code && (
          <div className="selectable rounded-xl bg-muted py-5 text-center font-mono text-4xl font-semibold tracking-[0.12em]">
            {`${p.code.slice(0, 3)} ${p.code.slice(3)}`}
          </div>
        )}
        {p?.phase === "confirm" && (
          <label className="flex items-start gap-2.5 text-sm">
            <input
              type="checkbox"
              data-testid="pair-own"
              className="mt-0.5 size-4 accent-primary"
              checked={!!p.own}
              onChange={(e) => setPairOwn(e.target.checked)}
            />
            This is my own device: accept its files without asking
          </label>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={cancelPair}>
            {p?.phase === "error" || p?.phase === "waiting" ? "Close" : "Cancel"}
          </Button>
          {p?.phase === "confirm" && <Button onClick={confirmPair}>Codes match</Button>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export function IncomingDialog() {
  const { incoming } = useStore();
  const t = incoming[0];
  return (
    <Dialog open={!!t} onOpenChange={(open) => { if (!open) answerIncoming(false); }}>
      <DialogContent showCloseButton={false} onInteractOutside={(e) => e.preventDefault()}>
        <DialogHeader>
          <DialogTitle>Incoming files</DialogTitle>
          <DialogDescription>
            {t && `${t.peer_name} wants to send you ${describe(t)}${t.total_bytes ? ` (${size(t.total_bytes)})` : ""}.`}
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" onClick={() => answerIncoming(false)}>Decline</Button>
          <Button variant="outline" onClick={() => answerIncoming(true, true)}>Always accept from {t?.peer_name}</Button>
          <Button onClick={() => answerIncoming(true)}>Accept</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** "Send to which device?" for Send with Sharere and ⌘V. */
export function ChooseDialog() {
  const { choosing, devices } = useStore();
  const online = devices.filter((d) => d.paired && d.online);
  const n = choosing?.paths?.length ?? 0;
  return (
    <Dialog open={!!choosing} onOpenChange={(open) => { if (!open) closeChooser(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Send to which device?</DialogTitle>
          <DialogDescription>
            {!online.length
              ? "Looking for your devices… Make sure the other laptop has Sharere open on the same Wi-Fi."
              : choosing?.text ? "The text you copied." : `${n} item${n === 1 ? "" : "s"} selected.`}
          </DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-2">
          {online.map((d) => (
            <button
              key={d.id}
              type="button"
              onClick={() => chooseTarget(d)}
              className="flex items-center gap-3 rounded-xl border bg-card px-3 py-2.5 text-left transition-colors hover:border-primary/50 hover:bg-primary/5"
            >
              <span className="grid size-9 place-items-center rounded-lg bg-linear-135 from-primary to-brand-2 text-white">
                <LaptopIcon className="size-4.5" />
              </span>
              <span className="truncate font-semibold">{d.name}</span>
            </button>
          ))}
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={closeChooser}>Cancel</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export function ConfirmDialog() {
  const { confirm: c } = useStore();
  return (
    <AlertDialog open={!!c} onOpenChange={(open) => { if (!open) c?.resolve(false); }}>
      <AlertDialogContent data-dialog="confirm">
        <AlertDialogHeader>
          <AlertDialogTitle>{c?.title}</AlertDialogTitle>
          <AlertDialogDescription>{c?.text}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel onClick={() => c?.resolve(false)}>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => c?.resolve(true)}>{c?.ok}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/** Settings › Remove Sharere from this computer. */
export function RemoveDialog() {
  const { removeOpen, info, transfers } = useStore();
  const [withData, setWithData] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (removeOpen) { setWithData(false); setBusy(false); }
  }, [removeOpen]);
  const running = [...transfers.values()].some((t) => t.status === "active");
  return (
    <AlertDialog open={removeOpen} onOpenChange={(open) => { if (!open && !busy) closeRemove(); }}>
      <AlertDialogContent data-dialog="remove">
        <AlertDialogHeader>
          <AlertDialogTitle>Remove Sharere from this computer?</AlertDialogTitle>
          <AlertDialogDescription>
            {info?.os === "macos" ? "Sharere moves to the Trash and quits."
              : info?.package ? "Sharere removes its menu and login entries and quits. Then finish in a terminal with: sudo apt remove sharere."
              : "Sharere is uninstalled and quits."}
            {running && " Transfers in progress stop."} Files you've received stay where they are.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <label className="flex items-start gap-2.5 text-sm">
          <input type="checkbox" data-testid="remove-data" className="mt-0.5 size-4 accent-primary"
            disabled={busy} checked={withData} onChange={(e) => setWithData(e.target.checked)} />
          <span>
            Also delete pairings, settings, logs and this device's key
            <span className="block text-xs text-muted-foreground">
              Unfinished downloads too. This can't be undone. If you install Sharere again, you'll have to pair your devices again.
            </span>
          </span>
        </label>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={busy} onClick={closeRemove}>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" disabled={busy}
            onClick={(e) => { e.preventDefault(); setBusy(true); removeApp(withData); }}>
            Remove
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/** Received text that couldn't be copied to the clipboard automatically. */
export function TextDialog() {
  const { text } = useStore();
  return (
    <Dialog open={!!text} onOpenChange={(open) => { if (!open) closeText(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{text?.title}</DialogTitle>
          <DialogDescription>It couldn't be copied to your clipboard automatically.</DialogDescription>
        </DialogHeader>
        <Textarea readOnly rows={6} value={text?.body ?? ""} aria-label="Received text" />
        <DialogFooter>
          <Button variant="outline" onClick={closeText}>Close</Button>
          <Button onClick={copyText}>Copy</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** First launch: what should other devices call this one? */
export function NameDialog() {
  const { askName, info } = useStore();
  const [name, setName] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (askName) {
      setName(info?.settings.device_name ?? "");
      setTimeout(() => input.current?.select());
    }
  }, [askName]); // eslint-disable-line react-hooks/exhaustive-deps
  const submit = () => saveName(name);
  return (
    // Escape keeps the suggested name rather than leaving it unconfirmed.
    <Dialog open={askName} onOpenChange={(open) => { if (!open) submit(); }}>
      <DialogContent showCloseButton={false} onInteractOutside={(e) => e.preventDefault()}>
        <form onSubmit={(e) => { e.preventDefault(); submit(); }} className="grid gap-4">
          <DialogHeader>
            <DialogTitle>Welcome to Sharere</DialogTitle>
            <DialogDescription>You can change it later in Settings.</DialogDescription>
          </DialogHeader>
          <div className="grid gap-2">
            <Label htmlFor="name-input">What should your other devices call this one?</Label>
            <Input id="name-input" ref={input} maxLength={64} required value={name} onChange={(e) => setName(e.target.value)} />
          </div>
          <DialogFooter>
            <Button type="submit">Continue</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
