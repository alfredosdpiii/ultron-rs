import { Camera, GitBranch, Terminal, AlertCircle } from "lucide-react";
import { thumbAssetUrl } from "../api/tauri";
import type { ComponentNode, OverlayEntry, OverlayKind } from "../types";

interface HoverOverlayCardProps {
  component: ComponentNode;
  overlays: OverlayEntry[];
  activeLayers: Set<OverlayKind>;
  onTriggerCapture: () => void;
}

export function HoverOverlayCard({
  component,
  overlays,
  activeLayers,
  onTriggerCapture,
}: HoverOverlayCardProps) {
  const visible = overlays.filter(
    (entry) => entry.component_id === component.id && activeLayers.has(entry.kind),
  );
  if (visible.length === 0) {
    return null;
  }

  return (
    <div className="pointer-events-auto absolute bottom-4 left-4 z-30 w-96 rounded-md border border-[#3a3834] bg-[#141413]/95 p-3 shadow-2xl backdrop-blur">
      <div className="mb-2 flex items-center justify-between border-b border-[#262624] pb-2">
        <div>
          <div className="text-xs font-semibold text-[#ece8e0]">{component.name}</div>
          <div className="font-mono text-[10px] text-[#8d887f]">Code → Reality Overlay ({visible.length})</div>
        </div>
        <button
          type="button"
          onClick={onTriggerCapture}
          className="rounded border border-[#2f2e2b] bg-[#1b1b19] px-2 py-0.5 text-[10px] text-[#c7c2b8] hover:border-[#57534e]"
        >
          Refresh
        </button>
      </div>

      <div className="max-h-72 space-y-2.5 overflow-y-auto pr-1">
        {visible.slice(0, 4).map((entry) => {
          const imgUrl = thumbAssetUrl(entry.asset_path);
          return (
            <div key={entry.id} className="rounded border border-[#272724] bg-[#0f0f0e] p-2">
              <div className="mb-1.5 flex items-center justify-between gap-2">
                <span className="flex items-center gap-1.5 text-[11px] font-medium text-[#ece8e0]">
                  {entry.kind === "ui_screenshot" && <Camera className="h-3 w-3 text-[#7aa2f7]" />}
                  {entry.kind === "backend_flow" && <GitBranch className="h-3 w-3 text-[#38bdf8]" />}
                  {entry.kind === "cli_snapshot" && <Terminal className="h-3 w-3 text-[#a78bfa]" />}
                  {entry.title}
                </span>
                {entry.stale && (
                  <span className="flex items-center gap-1 rounded bg-[#3b2f16] px-1.5 py-0.5 font-mono text-[9px] text-[#f3c669]">
                    <AlertCircle className="h-2.5 w-2.5" />
                    stale
                  </span>
                )}
              </div>

              {entry.kind === "ui_screenshot" && imgUrl && (
                <div className="relative overflow-hidden rounded border border-[#272724]">
                  <img src={imgUrl} alt={entry.title} className="block h-36 w-full object-cover object-top" />
                  {entry.bboxes.slice(0, 4).map((box, idx) => (
                    <div
                      key={`${entry.id}-box-${idx}`}
                      style={{
                        left: `${Math.min(92, (box.x / 1280) * 100)}%`,
                        top: `${Math.min(88, (box.y / 800) * 100)}%`,
                        width: `${Math.max(8, (box.width / 1280) * 100)}%`,
                        height: `${Math.max(10, (box.height / 800) * 100)}%`,
                      }}
                      className="pointer-events-none absolute rounded-sm border border-[#7aa2f7] bg-[#7aa2f7]/20"
                    />
                  ))}
                </div>
              )}

              {entry.kind === "backend_flow" && (
                <div className="space-y-1 font-mono text-[10px] text-[#b5b0a6]">
                  {entry.flow_steps.map((step, idx) => (
                    <div key={`${entry.id}-step-${idx}`} className="flex items-center gap-1.5">
                      <span className="rounded bg-[#1e293b] px-1 py-0.5 text-[9px] uppercase text-[#7dd3fc]">
                        {step.kind}
                      </span>
                      <span className="truncate text-[#ece8e0]">{step.label}</span>
                      <span className="ml-auto text-[#6f6b64]">:{step.line}</span>
                    </div>
                  ))}
                </div>
              )}

              {entry.kind === "cli_snapshot" && (
                <div className="space-y-1.5">
                  <div className="rounded bg-[#161614] px-2 py-1 font-mono text-[10px] text-[#d6d2c9]">
                    $ {entry.route_or_command}
                  </div>
                  {imgUrl && (
                    <img src={imgUrl} alt={entry.title} className="block w-full rounded border border-[#272724]" />
                  )}
                  {entry.cli_flags.length > 0 && (
                    <div className="flex flex-wrap gap-1">
                      {entry.cli_flags.slice(0, 8).map((flag) => (
                        <span
                          key={flag}
                          className="rounded border border-[#2d2b38] bg-[#1a1824] px-1.5 py-0.5 font-mono text-[9px] text-[#c4b5fd]"
                        >
                          {flag}
                        </span>
                      ))}
                    </div>
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
