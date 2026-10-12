import { getCurrentWindow } from "@tauri-apps/api/window";

const appWindow = getCurrentWindow();

const resizeHandles = [
  { direction: "North", style: "top-0 inset-x-2 h-1 cursor-n-resize" },
  { direction: "South", style: "bottom-0 inset-x-2 h-1 cursor-s-resize" },
  { direction: "East", style: "right-0 inset-y-2 w-1 cursor-e-resize" },
  { direction: "West", style: "left-0 inset-y-2 w-1 cursor-w-resize" },
  { direction: "NorthEast", style: "top-0 right-0 h-2 w-2 cursor-ne-resize" },
  { direction: "NorthWest", style: "top-0 left-0 h-2 w-2 cursor-nw-resize" },
  { direction: "SouthEast", style: "bottom-0 right-0 h-2 w-2 cursor-se-resize" },
  { direction: "SouthWest", style: "bottom-0 left-0 h-2 w-2 cursor-sw-resize" },
] as const;

export function WindowResizeHandles() {
  return (
    <div className="fixed inset-0 z-[10000] pointer-events-none" aria-hidden="true">
      {resizeHandles.map(({ direction, style }) => (
        <div
          key={direction}
          className={`absolute pointer-events-auto ${style}`}
          onMouseDown={(event) => {
            if (event.button !== 0) return;
            event.preventDefault();
            event.stopPropagation();
            void appWindow.startResizeDragging(direction).catch((error) => {
              console.error("Failed to resize window:", error);
            });
          }}
        />
      ))}
    </div>
  );
}

export function WindowControls() {
  return (
    <div className="flex items-center gap-1" onMouseDown={(event) => event.stopPropagation()}>
      <button onClick={() => appWindow.minimize()} className="window-control" aria-label="Minimize" title="Minimize">−</button>
      <button onClick={() => appWindow.toggleMaximize()} className="window-control" aria-label="Maximize" title="Maximize">□</button>
      <button onClick={() => appWindow.close()} className="window-control hover:bg-red-500/80" aria-label="Close" title="Close">×</button>
    </div>
  );
}

export function WindowDragRegion() {
  return <div className="absolute inset-0 -z-0" data-tauri-drag-region />;
}
