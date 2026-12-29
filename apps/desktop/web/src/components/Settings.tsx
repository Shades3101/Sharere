import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Separator } from "@/components/ui/separator";
import { Switch } from "@/components/ui/switch";
import {
  checkUpdate, chooseFolder, closeSettings, copyDiagnostics, openLogs, openRemove, quit, saveSettings, useStore,
  type Settings as SettingsT,
} from "@/lib/store";

export function SettingsDialog() {
  const { settingsOpen, info } = useStore();
  const [form, setForm] = useState<SettingsT | null>(null);
  const [autostart, setAutostart] = useState(false);
  useEffect(() => {
    // Fresh values each time it opens.
    if (settingsOpen && info) {
      setForm({ ...info.settings });
      setAutostart(info.autostart);
    }
  }, [settingsOpen]); // eslint-disable-line react-hooks/exhaustive-deps
  const set = (patch: Partial<SettingsT>) => setForm((f) => (f ? { ...f, ...patch } : f));

  return (
    <Dialog open={settingsOpen && !!form} onOpenChange={(open) => { if (!open) closeSettings(); }}>
      {/* The title and the buttons stay in view; what's between them scrolls. */}
      <DialogContent className="flex flex-col overflow-hidden sm:max-w-md">
        {form && (
          <form
            className="flex min-h-0 flex-col"
            onSubmit={(e) => {
              e.preventDefault();
              const { name_confirmed: _, ...rest } = form;
              saveSettings({ ...rest, device_name: form.device_name.trim() }, autostart);
            }}
          >
            <DialogHeader>
              <DialogTitle>Settings</DialogTitle>
              <DialogDescription>Sharere {info?.version}</DialogDescription>
            </DialogHeader>

            <div data-part="settings-body" className="-mx-4 my-3 grid min-h-0 gap-5 overflow-y-auto px-4 py-1">
              <div className="grid gap-2">
                <Label htmlFor="set-name">This device's name</Label>
                <Input id="set-name" maxLength={64} required value={form.device_name}
                  onChange={(e) => set({ device_name: e.target.value })} />
              </div>

              <div className="grid gap-2">
                <Label htmlFor="set-dir">Save received files to</Label>
                <div className="flex gap-2">
                  <Input id="set-dir" readOnly value={form.download_dir} />
                  <Button type="button" variant="outline"
                    onClick={async () => { const dir = await chooseFolder(); if (dir) set({ download_dir: dir }); }}>
                    Change…
                  </Button>
                </div>
              </div>

              <div className="grid gap-3.5">
                <Toggle id="set-ask" label="Ask before receiving files from every device, even ones set to accept automatically" checked={form.ask_before_receiving}
                  onChange={(v) => set({ ask_before_receiving: v })} />
                <Toggle id="set-visible" label="Visible to my devices on this network" checked={form.visible}
                  onChange={(v) => set({ visible: v })} />
                <div className="grid gap-1">
                  <Toggle id="set-internet" label="Send over the internet" checked={form.internet ?? true}
                    onChange={(v) => set({ internet: v })} />
                  <p className="text-xs text-muted-foreground">
                    Reach paired devices on other networks, and pair with someone far away. When a direct connection
                    isn't possible, files go through n0's free relay servers. They can't read your files, but see this
                    device's ID, its IP address and when it's online.
                  </p>
                </div>
                <Toggle id="set-autostart" label="Open Sharere when I log in" checked={autostart} onChange={setAutostart} />
              </div>

              <Separator />

              <div className="grid gap-1.5 text-xs text-muted-foreground">
                <p className="break-all">Device ID: <code>{info?.id}</code></p>
                <p className="flex flex-wrap items-center gap-x-3 gap-y-1">
                  <span>Something not working?</span>
                  <Button type="button" variant="link" size="xs" className="h-auto p-0" onClick={copyDiagnostics}>Copy diagnostics</Button>
                  <Button type="button" variant="link" size="xs" className="h-auto p-0" onClick={openLogs}>Open logs folder</Button>
                  <Button type="button" variant="link" size="xs" className="h-auto p-0" onClick={() => checkUpdate(false)}>Check for updates</Button>
                </p>
                <p>
                  <Button type="button" variant="link" size="xs" className="h-auto p-0" onClick={openRemove}>Remove Sharere from this computer…</Button>
                </p>
              </div>
            </div>

            <DialogFooter className="flex-row justify-between sm:justify-between">
              <Button type="button" variant="destructive" onClick={quit}>Quit Sharere</Button>
              <div className="flex gap-2">
                <Button type="button" variant="outline" onClick={closeSettings}>Cancel</Button>
                <Button type="submit">Save</Button>
              </div>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}

function Toggle({ id, label, checked, onChange }: { id: string; label: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <div className="flex items-center justify-between gap-4">
      <Label htmlFor={id} className="font-normal">{label}</Label>
      <Switch id={id} checked={checked} onCheckedChange={onChange} />
    </div>
  );
}
