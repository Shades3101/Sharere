import { ClipboardIcon, FileIcon, FolderIcon, LaptopIcon, Trash2Icon } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu, DropdownMenuCheckboxItem, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel,
  DropdownMenuSeparator, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { cn } from "@/lib/utils";
import { osName } from "@/lib/format";
import {
  forget, myDevices, nearbyDevices, needsUpdate, openFar, sendCopiedTo, sendFilesTo, setAutoAccept, showHelp,
  startPairing, useStore, type Device,
} from "@/lib/store";
import { Section } from "./Section";

export function Devices() {
  const s = useStore();
  const mine = myDevices();
  const paste = s.info?.os === "macos" ? "⌘V" : "Ctrl+V";
  return (
    <Section
      title="Send to"
      hint={mine.some((d) => d.online) ? `Drag files onto a device, or press ${paste} to send what you copied` : undefined}
      action={
        <Button variant="link" size="sm" className="h-auto p-0" onClick={openFar}>Pair with someone far away</Button>
      }
    >
      {mine.length > 0 ? (
        <div className="grid grid-cols-[repeat(auto-fill,minmax(190px,1fr))] gap-3.5">
          {mine.map((d) => <DeviceTile key={d.id} device={d} dropTarget={s.dropTarget === d.id} dragging={s.dragging} />)}
        </div>
      ) : (
        <div className="rounded-2xl border border-dashed bg-card p-6 text-muted-foreground">
          <p className="mb-1 font-semibold text-foreground">No paired devices yet</p>
          <p>
            Install Sharere on your other laptop and open it on the same Wi-Fi. It will show up below under{" "}
            <b className="text-foreground">New devices nearby</b> — click <b className="text-foreground">Pair</b> to
            connect them. You only do this once.
          </p>
          <p className="mt-2">
            In different places? Use <b className="text-foreground">Pair with someone far away</b>.
          </p>
        </div>
      )}
    </Section>
  );
}

function DeviceTile({ device: d, dropTarget, dragging }: { device: Device; dropTarget: boolean; dragging: boolean }) {
  const outdated = needsUpdate(d);
  const title = outdated ? `${d.name} has Sharere ${d.version}, which can't receive from this version`
    : d.online ? `Send to ${d.name}` : `${d.name} is offline`;
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          data-device-id={d.id}
          title={title}
          className={cn(
            "group relative flex flex-col items-center gap-1 overflow-hidden rounded-2xl border bg-card px-3.5 pt-6 text-center outline-none transition-all",
            "focus-visible:ring-3 focus-visible:ring-ring/50",
            d.online
              ? "shadow-sm hover:-translate-y-0.5 hover:border-primary/50 hover:shadow-lg hover:shadow-primary/10"
              : "opacity-75",
            dragging && d.online && "border-dashed border-primary",
            dragging && !d.online && "opacity-40",
            dropTarget && "scale-[1.03] border-solid border-primary bg-primary/5",
          )}
        >
          <span className="absolute top-3 right-3 rounded-full bg-muted px-2 py-0.5 text-[11px] text-muted-foreground">
            {osName(d.os)}
          </span>
          <span
            className={cn(
              "mb-1.5 grid size-15 place-items-center rounded-2xl",
              d.online
                ? "bg-linear-135 from-primary to-brand-2 text-white shadow-md shadow-primary/30"
                : "bg-muted text-muted-foreground",
            )}
          >
            <LaptopIcon className="size-7" strokeWidth={1.6} />
          </span>
          <span className={cn("max-w-full truncate text-[15px] font-semibold", !d.online && "text-muted-foreground")}>
            {d.name}
          </span>
          {outdated ? (
            <StatusBadge tone="warning">Needs update</StatusBadge>
          ) : d.online ? (
            <StatusBadge tone="success">{d.path === "relay" ? "Online · via relay" : d.path === "direct" ? "Online · over the internet" : "Online"}</StatusBadge>
          ) : (
            <StatusBadge tone="muted">Offline</StatusBadge>
          )}
          <span
            className={cn(
              "-mx-3.5 mt-3.5 self-stretch border-t px-2.5 py-2.5 text-xs",
              outdated ? "bg-warning/10 text-warning"
                : d.online ? "bg-primary/5 font-medium text-primary"
                : "text-muted-foreground",
              dropTarget && "bg-primary text-primary-foreground",
            )}
          >
            {outdated ? `Update Sharere on ${d.name}` : d.online ? "Click or drop files to send" : "Open Sharere on it to send"}
          </span>
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent className="w-56" align="start">
        <DropdownMenuLabel className="truncate">{d.name}</DropdownMenuLabel>
        <DropdownMenuItem disabled={!d.online} onSelect={() => sendFilesTo(d, false)}>
          <FileIcon /> Send files…
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!d.online} onSelect={() => sendFilesTo(d, true)}>
          <FolderIcon /> Send a folder…
        </DropdownMenuItem>
        <DropdownMenuItem disabled={!d.online} onSelect={() => sendCopiedTo(d)}>
          <ClipboardIcon /> Send what I copied
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuCheckboxItem
          checked={!!d.auto_accept}
          onCheckedChange={(on) => setAutoAccept(d.id, on === true)}
        >
          Accept files without asking
        </DropdownMenuCheckboxItem>
        <DropdownMenuItem variant="destructive" onSelect={() => forget(d)}>
          <Trash2Icon /> Forget this device
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function StatusBadge({ tone, children }: { tone: "success" | "warning" | "muted"; children: React.ReactNode }) {
  return (
    <Badge
      variant="secondary"
      className={cn(
        "gap-1.5 rounded-full font-medium",
        tone === "success" && "bg-success/15 text-success",
        tone === "warning" && "bg-warning/15 text-warning",
      )}
    >
      <span
        className={cn(
          "size-1.5 rounded-full",
          tone === "success" ? "bg-success" : tone === "warning" ? "bg-warning" : "bg-muted-foreground",
        )}
      />
      {children}
    </Badge>
  );
}

export function Nearby() {
  useStore();
  const nearby = nearbyDevices();
  if (!nearby.length) return null;
  return (
    <Section title="New devices nearby" hint="Pair once, then you can send files between them">
      <div className="flex flex-col gap-2">
        {nearby.map((d) => (
          <div key={d.id} className="flex items-center gap-3 rounded-xl border border-dashed bg-card px-3.5 py-3">
            <span className="grid size-10 flex-none place-items-center rounded-xl bg-muted text-muted-foreground">
              <LaptopIcon className="size-5" />
            </span>
            <div className="min-w-0 flex-1">
              <div className="truncate font-semibold">{d.name}</div>
              <div className="truncate text-xs text-muted-foreground">
                {osName(d.os)} · not paired{needsUpdate(d) ? ` · Sharere ${d.version}, needs update` : ""}
              </div>
            </div>
            <Button size="sm" onClick={() => startPairing(d)}>Pair</Button>
          </div>
        ))}
      </div>
    </Section>
  );
}

export function Help() {
  const s = useStore();
  if (!showHelp()) return null;
  return (
    <aside className="mt-5 rounded-2xl border bg-card p-5 text-sm text-muted-foreground">
      <p className="mb-2 font-semibold text-foreground">Can't see your other laptop?</p>
      <ul className="list-disc space-y-1 pl-5">
        <li>
          Both laptops need Sharere open and must be on the <b className="text-foreground">same Wi-Fi</b>. Guest or
          public Wi-Fi often blocks devices from seeing each other.
        </li>
        {s.info?.os === "macos" && (
          <li>On a Mac, allow Sharere in <b className="text-foreground">System Settings › Privacy &amp; Security › Local Network</b>.</li>
        )}
        {s.info?.os === "windows" && (
          <li>On Windows, if asked, allow Sharere through the firewall (tick <b className="text-foreground">Public networks</b> too if you use it on public Wi-Fi).</li>
        )}
      </ul>
    </aside>
  );
}
