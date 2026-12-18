// The app's backend, reached through Tauri's global API (`withGlobalTauri`).
// Tests install a fake one on `window.__TAURI__` before the app loads.

export type Unlisten = () => void;

export interface DragDropPayload {
  type: "enter" | "over" | "drop" | "leave";
  paths?: string[];
  position?: { x: number; y: number };
}

interface TauriGlobal {
  core: { invoke: <T = unknown>(cmd: string, args?: Record<string, unknown>) => Promise<T> };
  event: { listen: (name: string, cb: (e: { payload: any }) => void) => Promise<Unlisten> };
  webview: {
    getCurrentWebview: () => {
      onDragDropEvent: (cb: (e: { payload: DragDropPayload }) => void) => Promise<Unlisten>;
    };
  };
}

declare global {
  interface Window {
    __TAURI__: TauriGlobal;
  }
}

export const invoke = <T = unknown>(cmd: string, args?: Record<string, unknown>) =>
  window.__TAURI__.core.invoke<T>(cmd, args);

export const listen = (name: string, cb: (payload: any) => void) =>
  window.__TAURI__.event.listen(name, (e) => cb(e.payload));

export const onDragDrop = (cb: (p: DragDropPayload) => void) =>
  window.__TAURI__.webview.getCurrentWebview().onDragDropEvent((e) => cb(e.payload));
