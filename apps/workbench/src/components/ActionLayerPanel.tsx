import { useEffect, useMemo, useRef, useState } from "react";
import { Camera, ArrowRight, RefreshCw, Maximize2, Minimize2, X } from "lucide-react";
import { readSourceFile } from "../api/tauri";
import { useAssetUrl } from "../hooks/useAssetUrl";
import { tokenizeLine } from "../lib/highlight";
import type { ComponentNode, OverlayEntry, SideEffect, SymbolEntry } from "../types";

interface ActionLayerPanelProps {
  repoPath: string | undefined;
  component: ComponentNode;
  overlays: OverlayEntry[];
  effects: SideEffect[];
  focusedSymbol?: SymbolEntry | null;
  enlarged: boolean;
  onToggleEnlarge: () => void;
  onTriggerCapture: () => void;
}

export function ActionLayerPanel({
  repoPath,
  component,
  overlays,
  effects,
  focusedSymbol,
  enlarged,
  onToggleEnlarge,
  onTriggerCapture,
}: ActionLayerPanelProps) {
  const componentOverlays = useMemo(
    () => overlays.filter((entry) => entry.component_id === component.id),
    [overlays, component.id],
  );

  const [activeFile, setActiveFile] = useState<string>(component.file_paths[0] ?? "");
  const [highlightStart, setHighlightStart] = useState<number>(1);
  const [highlightEnd, setHighlightEnd] = useState<number>(1);
  const [activeSymName, setActiveSymName] = useState<string | null>(null);
  const [sourceText, setSourceText] = useState<string>("");
  const [loadingFile, setLoadingFile] = useState(false);
  const [activeOverlayIdx, setActiveOverlayIdx] = useState(0);
  const [lightboxOpen, setLightboxOpen] = useState(false);
  const focusLineRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    setActiveFile(component.file_paths[0] ?? "");
    setHighlightStart(1);
    setHighlightEnd(1);
    setActiveSymName(null);
    setActiveOverlayIdx(0);
  }, [component.id, component.file_paths]);

  useEffect(() => {
    if (focusedSymbol) {
      setActiveFile(focusedSymbol.file);
      setHighlightStart(focusedSymbol.line);
      setHighlightEnd(Math.max(focusedSymbol.line, focusedSymbol.end_line));
      setActiveSymName(focusedSymbol.name);
    }
  }, [focusedSymbol]);

  useEffect(() => {
    if (!activeFile) {
      setSourceText("");
      return;
    }
    let cancelled = false;
    setLoadingFile(true);
    readSourceFile(repoPath, activeFile)
      .then((text) => {
        if (!cancelled) {
          setSourceText(text);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setSourceText(`// Unable to read ${activeFile}: ${String(err)}`);
        }
      })
      .finally(() => {
        if (!cancelled) {
          setLoadingFile(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [repoPath, activeFile]);

  useEffect(() => {
    focusLineRef.current?.scrollIntoView({ block: "center", behavior: "smooth" });
  }, [highlightStart, sourceText]);

  // Automatically switch to the screenshot that matches the currently open file!
  useEffect(() => {
    if (!activeFile || componentOverlays.length === 0) {
      return;
    }
    const exactIdx = componentOverlays.findIndex(
      (ov) =>
        ov.symbol_id === activeFile ||
        ov.route_or_command === activeFile ||
        ov.flow_steps.some((step) => step.file === activeFile),
    );
    if (exactIdx >= 0) {
      setActiveOverlayIdx(exactIdx);
      return;
    }
    const stem = (activeFile.split("/").pop() ?? "").replace(/\.[^.]+$/, "").toLowerCase();
    const stemTokens = stem.split(/[-_]/).filter((tok) => tok.length >= 3);
    const fuzzyIdx = componentOverlays.findIndex((ov) => {
      const hay = `${ov.title} ${ov.route_or_command}`.toLowerCase();
      return stemTokens.some((tok) => hay.includes(tok));
    });
    if (fuzzyIdx >= 0) {
      setActiveOverlayIdx(fuzzyIdx);
    }
  }, [activeFile, componentOverlays]);

  const fileSymbols = useMemo(
    () => component.symbols.filter((sym) => sym.file === activeFile).slice(0, 24),
    [component.symbols, activeFile],
  );

  const componentEffects = useMemo(
    () => effects.filter((eff) => eff.component_id === component.id).slice(0, 6),
    [effects, component.id],
  );

  const selectedOverlay = componentOverlays[activeOverlayIdx] ?? componentOverlays[0] ?? null;
  const screenshotUrl = useAssetUrl(selectedOverlay?.asset_path);
  const tokenizedLines = useMemo(
    () => sourceText.split("\n").map((line) => tokenizeLine(line, activeFile)),
    [sourceText, activeFile],
  );

  const shortFileName = activeFile.split("/").pop() ?? activeFile;

  return (
    <section className="flex min-h-0 flex-1 bg-[#0e0e0d]">
      {/* Left 60% (or 100% when no capture): Calm 14px/21px Code Reader */}
      <div
        className={`flex min-w-0 flex-col border-r border-[#2a2a27] ${
          selectedOverlay ? "flex-[3]" : "flex-1"
        }`}
      >
        {/* Single clean breadcrumb bar: file › function() + subtle selectors */}
        <div className="flex h-10 shrink-0 items-center justify-between gap-3 border-b border-[#242421] bg-[#131312] px-4">
          <div className="flex min-w-0 items-center gap-2 text-[13px]">
            <select
              value={activeFile}
              onChange={(event) => {
                setActiveFile(event.target.value);
                setHighlightStart(1);
                setHighlightEnd(1);
                setActiveSymName(null);
              }}
              className="max-w-[260px] truncate rounded border border-transparent bg-transparent font-mono text-[13px] font-medium text-[#ece8e0] outline-none hover:border-[#2a2a27] focus:border-[#4b4843]"
            >
              {component.file_paths.map((path) => (
                <option key={path} value={path} className="bg-[#151513] text-[#ece8e0]">
                  {path.split("/").pop() ?? path}
                </option>
              ))}
            </select>

            {fileSymbols.length > 0 && (
              <>
                <span className="text-[#57534e]">›</span>
                <select
                  value={activeSymName ?? ""}
                  onChange={(event) => {
                    const sym = fileSymbols.find((s) => s.name === event.target.value);
                    if (sym) {
                      setHighlightStart(sym.line);
                      setHighlightEnd(Math.max(sym.line, sym.end_line));
                      setActiveSymName(sym.name);
                    }
                  }}
                  className="max-w-[220px] truncate rounded border border-transparent bg-transparent font-mono text-[13px] text-[#7aa2f7] outline-none hover:border-[#2a2a27]"
                >
                  <option value="" className="bg-[#151513] text-[#9c968c]">
                    {shortFileName} (top)
                  </option>
                  {fileSymbols.map((sym) => (
                    <option key={sym.id} value={sym.name} className="bg-[#151513] text-[#ece8e0]">
                      {sym.name}() :{sym.line}
                    </option>
                  ))}
                </select>
              </>
            )}
          </div>

          <div className="flex items-center gap-2 text-xs text-[#8d887f]">
            {componentEffects.length > 0 && (
              <span className="hidden font-mono text-[11px] text-[#d9a757] lg:inline">
                {componentEffects.length} side effect{componentEffects.length === 1 ? "" : "s"}
              </span>
            )}
            {!selectedOverlay && (
              <button
                type="button"
                onClick={onTriggerCapture}
                className="rounded border border-[#2a2a27] bg-[#181816] px-2 py-0.5 text-xs text-[#c7c2b8] hover:border-[#57534e]"
              >
                No capture · Capture
              </button>
            )}
          </div>
        </div>

        <div className="min-h-0 flex-1 overflow-auto bg-[#0e0e0d] px-2 py-3 font-mono text-[14px] leading-[21px]">
          {loadingFile ? (
            <div className="px-4 py-2 text-xs text-[#78746c]">Loading {activeFile}…</div>
          ) : (
            tokenizedLines.map((tokens, idx) => {
              const lineNo = idx + 1;
              const isFocus =
                activeSymName !== null && lineNo >= highlightStart && lineNo <= Math.min(highlightEnd, highlightStart + 24);
              return (
                <div
                  key={lineNo}
                  ref={lineNo === highlightStart ? focusLineRef : null}
                  className={`flex gap-4 px-2 ${
                    isFocus
                      ? "border-l-2 border-[#7aa2f7] bg-[#141a24]"
                      : "border-l-2 border-transparent"
                  }`}
                >
                  <span className="w-10 shrink-0 select-none text-right text-xs leading-[21px] text-[#524e48]">
                    {lineNo}
                  </span>
                  <span className="whitespace-pre">
                    {tokens.length === 0
                      ? " "
                      : tokens.map((tok, tIdx) => (
                          <span key={tIdx} className={tok.className}>
                            {tok.text}
                          </span>
                        ))}
                  </span>
                </div>
              );
            })
          )}
        </div>
      </div>

      {/* Right 40%: Connected Mocked Screen */}
      {selectedOverlay && (
        <div className="flex min-w-0 flex-[2] flex-col bg-[#131312]">
          <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-[#242421] bg-[#131312] px-3.5">
            <div className="flex min-w-0 items-center gap-2 text-[13px] font-medium text-[#ece8e0]">
              <Camera className="h-3.5 w-3.5 shrink-0 text-[#7aa2f7]" />
              <span className="truncate">{selectedOverlay.title}</span>
              <span
                className={`shrink-0 rounded px-1.5 py-0.5 font-mono text-[10px] uppercase ${
                  selectedOverlay.provenance === "observed"
                    ? "bg-[#142c1d] text-[#7dc991]"
                    : selectedOverlay.provenance === "resolved"
                      ? "bg-[#152436] text-[#7dd3fc]"
                      : "bg-[#2b2214] text-[#f3c669]"
                }`}
              >
                {selectedOverlay.kind === "blueprint_svg" ? "blueprint" : selectedOverlay.provenance}
              </span>
              {selectedOverlay.stubbed_deps.length > 0 && (
                <span
                  className="shrink-0 rounded border border-[#4a3918] bg-[#211a0c] px-1.5 py-0.5 font-mono text-[10px] text-[#f3c669]"
                  title={selectedOverlay.stubbed_deps.join(", ")}
                >
                  STUBBED
                </span>
              )}
            </div>

            <div className="flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                onClick={onTriggerCapture}
                className="rounded border border-[#2a2a27] bg-[#181816] p-1 text-[#9c968c] hover:text-[#ece8e0]"
                title="Recapture with Flashwright"
              >
                <RefreshCw className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={onToggleEnlarge}
                className="rounded border border-[#2a2a27] bg-[#181816] p-1 text-[#9c968c] hover:text-[#ece8e0]"
                title="Toggle enlarge (Space)"
              >
                {enlarged ? <Minimize2 className="h-3.5 w-3.5" /> : <Maximize2 className="h-3.5 w-3.5" />}
              </button>
            </div>
          </div>

          <div className="flex min-h-0 flex-1 flex-col gap-2.5 p-3">
            {selectedOverlay.flow_steps.length > 0 && (
              <div className="flex flex-wrap items-center gap-1.5 rounded border border-[#242421] bg-[#0e0e0d] px-2.5 py-1.5 font-mono text-xs">
                {selectedOverlay.flow_steps.map((step, idx) => (
                  <span key={`${step.file}-${idx}`} className="flex items-center gap-1.5">
                    {idx > 0 && <ArrowRight className="h-3.5 w-3.5 text-[#57534e]" />}
                    <button
                      type="button"
                      onClick={() => {
                        setActiveFile(step.file);
                        setHighlightStart(step.line);
                        setHighlightEnd(step.line + 8);
                        setActiveSymName(step.label);
                      }}
                      className={`rounded px-2 py-0.5 ${
                        step.kind === "ui"
                          ? "bg-[#162338] text-[#9ec2ff] hover:bg-[#1f314d]"
                          : "bg-[#1a2920] text-[#92d1a3] hover:bg-[#22382b]"
                      }`}
                    >
                      {step.label}
                    </button>
                  </span>
                ))}
              </div>
            )}

            <div className="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden rounded-lg border border-[#2a2a27] bg-[#0a0a09]">
              {screenshotUrl ? (
                <img
                  src={screenshotUrl}
                  alt={selectedOverlay.title}
                  onClick={() => setLightboxOpen(true)}
                  className="h-full w-full cursor-zoom-in object-contain p-1"
                  title="Click to inspect full-screen"
                />
              ) : (
                <div className="p-4 font-mono text-xs text-[#9c968c]">{selectedOverlay.route_or_command}</div>
              )}
            </div>

            {componentOverlays.length > 1 && (
              <div className="flex gap-1.5 overflow-x-auto pb-0.5">
                {componentOverlays.map((ov, idx) => (
                  <button
                    key={ov.id}
                    type="button"
                    onClick={() => setActiveOverlayIdx(idx)}
                    className={`shrink-0 rounded border px-2.5 py-1 text-xs ${
                      idx === activeOverlayIdx
                        ? "border-[#ece8e0] bg-[#ece8e0] font-medium text-[#111110]"
                        : "border-[#2a2a27] bg-[#171715] text-[#9c968c] hover:text-[#ece8e0]"
                    }`}
                  >
                    {ov.title}
                  </button>
                ))}
              </div>
            )}
          </div>
        </div>
      )}

      {lightboxOpen && screenshotUrl && (
        <div
          onClick={() => setLightboxOpen(false)}
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/85 p-8 backdrop-blur-sm"
        >
          <button
            type="button"
            onClick={() => setLightboxOpen(false)}
            className="absolute top-4 right-4 rounded-full border border-[#3a3834] bg-[#161614] p-2 text-[#ece8e0] hover:bg-[#252421]"
          >
            <X className="h-5 w-5" />
          </button>
          <img
            src={screenshotUrl}
            alt={selectedOverlay?.title ?? "Screen preview"}
            className="max-h-full max-w-full rounded-lg border border-[#3a3834] shadow-2xl"
          />
        </div>
      )}
    </section>
  );
}
