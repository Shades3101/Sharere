import { FolderOpenIcon, SettingsIcon, SparklesIcon, TriangleAlertIcon } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Toaster } from "@/components/ui/sonner";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import {
  dismissUpdate, installUpdate, openDownloads, openSettings, quitNow, retryStart, useStore,
} from "@/lib/store";
import { Activity } from "./components/Activity";
import { Devices, Help, Nearby } from "./components/Devices";
import {
  ChooseDialog, ConfirmDialog, FarDialog, IncomingDialog, NameDialog, PairDialog, RemoveDialog, TextDialog,
} from "./components/Dialogs";
import { SettingsDialog } from "./components/Settings";

export default function App() {
  return (
    <TooltipProvider delayDuration={400}>
      <Header />
      <main className="mx-auto max-w-[920px] px-5 pt-1 pb-12">
        <FatalBanner />
        <UpdateBanner />
        <Devices />
        <Nearby />
        <Help />
        <Activity />
      </main>
      <PairDialog />
      <FarDialog />
      <IncomingDialog />
      <ChooseDialog />
      <TextDialog />
      <NameDialog />
      <SettingsDialog />
      <RemoveDialog />
      <ConfirmDialog />
      <Toaster position="bottom-center" />
    </TooltipProvider>
  );
}

function Header() {
  const { info, fatal } = useStore();
  const visible = info?.settings.visible ?? false;
  return (
    <header className="sticky top-0 z-10 flex items-center gap-3 border-b bg-background/85 px-5 py-3 backdrop-blur-md">
      <div className="flex items-center gap-2 text-base font-bold tracking-tight">
        <img src="./icon.png" alt="" width={26} height={26} className="rounded-[7px]" />
        Sharere
      </div>
      <div
        className="ml-auto flex min-w-0 items-center gap-2 rounded-full border bg-card py-1 pr-3 pl-2.5 text-sm font-medium"
        title={fatal ? "Sharere isn't running" : visible ? "This device — visible to your devices" : "This device — hidden on this network"}
      >
        <span className="hidden text-xs font-normal text-muted-foreground sm:inline">This device</span>
        <span
          className={cn(
            "size-2 flex-none rounded-full",
            visible && !fatal ? "bg-success shadow-[0_0_0_3px] shadow-success/20" : "bg-muted-foreground",
          )}
        />
        <span className="truncate">{fatal ? "Not running" : info?.settings.device_name ?? "Starting…"}</span>
      </div>
      <Button variant="ghost" className="text-muted-foreground" onClick={openDownloads}
        title="Open the folder where received files are saved">
        <FolderOpenIcon />
        <span className="hidden sm:inline">Received files</span>
      </Button>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button variant="ghost" size="icon" className="text-muted-foreground" aria-label="Settings" onClick={openSettings}>
            <SettingsIcon />
          </Button>
        </TooltipTrigger>
        <TooltipContent>Settings</TooltipContent>
      </Tooltip>
    </header>
  );
}

function FatalBanner() {
  const { fatal, retrying } = useStore();
  if (!fatal) return null;
  // Settings (and its Quit button) need a running app, so offer both here.
  return (
    <Alert variant="destructive" className="mt-4" data-banner="fatal">
      <TriangleAlertIcon />
      <AlertTitle>Sharere couldn't start</AlertTitle>
      <AlertDescription>
        <p className="selectable">{fatal}</p>
        <div className="mt-2 flex gap-2">
          <Button size="sm" variant="outline" disabled={retrying} onClick={retryStart}>Try again</Button>
          <Button size="sm" variant="outline" disabled={retrying} onClick={quitNow}>Quit Sharere</Button>
        </div>
      </AlertDescription>
    </Alert>
  );
}

function UpdateBanner() {
  const { update, info } = useStore();
  if (!update) return null;
  return (
    <Alert className="mt-4 border-primary/30 bg-primary/5" data-banner="update">
      <SparklesIcon className="text-primary" />
      <AlertTitle>
        {update.installing ? "Downloading the update…" : `Sharere ${update.version} is available`}
      </AlertTitle>
      <AlertDescription>
        {!update.installing && <p>You have {info?.version ?? "an older version"}.</p>}
        <div className="mt-2 flex gap-2">
          <Button size="sm" disabled={update.installing} onClick={installUpdate}>Update and restart</Button>
          <Button size="sm" variant="outline" disabled={update.installing} onClick={dismissUpdate}>Later</Button>
        </div>
      </AlertDescription>
    </Alert>
  );
}
