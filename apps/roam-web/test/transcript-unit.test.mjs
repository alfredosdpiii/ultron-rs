import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const WEB_ROOT = path.resolve(TEST_DIR, "..");
const SDK_V1 = path.resolve(WEB_ROOT, "../../packages/roam-sdk/src/v1");

const ALIASES = {
	"@ultron/roam/v1": path.join(SDK_V1, "index.ts"),
	"@ultron/roam/v1/web": path.join(SDK_V1, "web.ts"),
	"@ultron/roam/v1/web/kit": path.join(SDK_V1, "web-kit.ts"),
};

registerHooks({
	resolve(specifier, context, nextResolve) {
		if (Object.prototype.hasOwnProperty.call(ALIASES, specifier)) {
			return { url: pathToFileURL(ALIASES[specifier]).href, shortCircuit: true };
		}
		return nextResolve(specifier, context);
	},
});

const { renderIncrementalMarkdown, parseMarkdownBlocks, sanitizeHtml } = await import("../src/stream/markdown.ts");
const {
	createTranscriptState,
	applyStreamPart,
	applyHistoryPage,
	applyHistoryAppended,
	applyReconnectResume,
	computeVirtualWindow,
	preserveScrollAnchor,
	setScrollPosition,
	restoreScrollPosition,
	buildSessionInfo,
	redactSensitiveText,
	canViewDebug,
} = await import("../src/stream/model.ts");
const {
	draftKey,
	reconcileStaleDraft,
	createComposerState,
	shouldSubmitOnKeyDown,
	computeMobileKeyboardInset,
	acceptClientSend,
	enqueueComposerItem,
	popNextComposerItem,
	addAttachment,
	updateAttachment,
	formatPromptWithAttachments,
	filterCompletions,
	DEFAULT_COMPLETIONS,
} = await import("../src/composer/model.ts");
const { buildEntryLink, parseEntryLink, resolveEntryIndex, computeScrollOffsetForEntry } = await import(
	"../src/entry-links/index.ts"
);

test("partial Markdown closes unclosed fences/code and strips XSS payloads", () => {
	const partial = "## Heading\n\n```ts\nconst x = 1;";
	const rendered = renderIncrementalMarkdown(partial);
	assert.equal(rendered.hasUnclosedFence, true);
	assert.equal(rendered.codeBlocks.length, 1);
	assert.equal(rendered.codeBlocks[0].language, "ts");
	assert.equal(rendered.codeBlocks[0].closed, false);

	const blocks = parseMarkdownBlocks(partial);
	assert.equal(blocks[0].kind, "heading");
	assert.equal(blocks[1].kind, "code");
	assert.equal(blocks[1].closed, false);

	const xss = '<script>alert(1)</script><img src=x onerror="alert(2)">[click](javascript:alert(3))';
	const safe = renderIncrementalMarkdown(xss);
	assert.equal(safe.html.includes("<script"), false);
	assert.equal(safe.html.includes("onerror="), false);
	assert.equal(safe.html.includes("javascript:"), false);
	assert.equal(sanitizeHtml('<a href="javascript:evil()">x</a>').includes("javascript:"), false);
});

test("IME composition and Shift+Enter never misfire submit", () => {
	assert.equal(shouldSubmitOnKeyDown({ key: "Enter", isComposing: true }), false);
	assert.equal(shouldSubmitOnKeyDown({ key: "Enter", composerIsComposing: true }), false);
	assert.equal(shouldSubmitOnKeyDown({ key: "Enter", keyCode: 229 }), false);
	assert.equal(shouldSubmitOnKeyDown({ key: "Enter", shiftKey: true }), false);
	assert.equal(shouldSubmitOnKeyDown({ key: "a" }), false);
	assert.equal(shouldSubmitOnKeyDown({ key: "Enter" }), true);
});

test("mobile keyboard inset handles virtual keyboard resize cleanly", () => {
	assert.equal(computeMobileKeyboardInset(844, 844, 0), 0);
	assert.equal(computeMobileKeyboardInset(844, 820, 0), 0);
	assert.equal(computeMobileKeyboardInset(844, 520, 0), 324);
	assert.equal(computeMobileKeyboardInset(844, 520, 24), 300);
});

test("image attachments, rapid-send dedup, steering vs FIFO queue, and completions", () => {
	let comp = createComposerState("sess-1", "main");
	comp = addAttachment(comp, {
		id: "att-1",
		name: "diagram.png",
		mimeType: "image/png",
		sizeBytes: 2048,
		status: "uploading",
	});
	comp = updateAttachment(comp, "att-1", { status: "uploaded", uploadRef: "upload://att-1/diagram.png" });
	assert.equal(comp.attachments[0].status, "uploaded");
	assert.equal(
		formatPromptWithAttachments("Look at this", comp.attachments),
		"Look at this\n[attachment:diagram.png:upload://att-1/diagram.png]",
	);

	const g1 = acceptClientSend(comp, "cid-1");
	assert.equal(g1.accepted, true);
	const g2 = acceptClientSend(g1.state, "cid-1");
	assert.equal(g2.accepted, false);

	let q = g1.state;
	q = enqueueComposerItem(q, { clientId: "f1", text: "first follow-up", mode: "follow-up", attachments: [] }, 1);
	q = enqueueComposerItem(q, { clientId: "f2", text: "second follow-up", mode: "follow-up", attachments: [] }, 2);
	q = enqueueComposerItem(q, { clientId: "s1", text: "urgent steer", mode: "steer", attachments: [] }, 3);
	const p1 = popNextComposerItem(q);
	assert.equal(p1.item?.clientId, "s1");
	const p2 = popNextComposerItem(p1.state);
	assert.equal(p2.item?.clientId, "f1");
	const p3 = popNextComposerItem(p2.state);
	assert.equal(p3.item?.clientId, "f2");

	assert.ok(filterCompletions("/st", DEFAULT_COMPLETIONS).some((c) => c.id === "stop"));
	assert.ok(filterCompletions("check @fi", DEFAULT_COMPLETIONS).some((c) => c.id === "files"));
	assert.equal(filterCompletions("plain text", DEFAULT_COMPLETIONS).length, 0);
});

test("draft isolation and stale draft conflict reconciliation", () => {
	const k1 = draftKey("sess-a", "main");
	const k2 = draftKey("sess-b", "main");
	assert.notEqual(k1, k2);
	const local = { key: k1, text: "local v2", updatedAtMs: 200, version: 2 };
	const stale = { key: k1, text: "stale v1", updatedAtMs: 999, version: 1 };
	const newer = { key: k1, text: "remote v3", updatedAtMs: 150, version: 3 };
	assert.equal(reconcileStaleDraft(local, stale).text, "local v2");
	assert.equal(reconcileStaleDraft(local, newer).text, "remote v3");
});

test("100k entry virtualized windowing, scroll anchor preservation, and restoration", () => {
	const win = computeVirtualWindow(100_000, 440_000, 360, 88, 6);
	assert.equal(win.totalHeightPx, 8_800_000);
	assert.ok(win.endIndex - win.startIndex <= 20);
	assert.equal(win.startIndex, 4994);

	let st = createTranscriptState("sess-1", "main");
	st = setScrollPosition(st, 1200, 5000, 360, "entry-14");
	assert.equal(st.scroll.pinnedToBottom, false);
	assert.equal(restoreScrollPosition(st, "sess-1", "main"), 1200);

	const kept = preserveScrollAnchor(st.scroll, 0, 5800, 360);
	assert.equal(kept.scrollTop, 1200);
	const prepended = preserveScrollAnchor(st.scroll, 352, 6152, 360);
	assert.equal(prepended.scrollTop, 1552);
});

test("sequence-tracked reconnect resume never duplicates or drops text across two devices", () => {
	const parts = [
		{ sessionId: "s1", turnId: "t1", partSeq: 1, kind: "text_delta", text: "Hello ", done: false },
		{ sessionId: "s1", turnId: "t1", partSeq: 2, kind: "text_delta", text: "world", done: false },
		{ sessionId: "s1", turnId: "t1", partSeq: 3, kind: "text_delta", text: "!", done: true },
	];
	let devA = createTranscriptState("s1");
	for (const p of parts) devA = applyStreamPart(devA, p);

	let devB = createTranscriptState("s1");
	devB = applyStreamPart(devB, parts[0]);
	devB = { ...devB, disconnected: true };
	devB = applyReconnectResume(devB, [], [parts[0], parts[2], parts[1], parts[2]]);

	assert.equal(devA.activeTurn?.text, "Hello world!");
	assert.equal(devB.activeTurn?.text, "Hello world!");

	const committed = {
		seq: 1,
		entryId: "e-1",
		sessionId: "s1",
		branchId: "main",
		turnId: "t1",
		epoch: 1,
		role: "assistant",
		content: "Hello world!",
		createdAtMs: 1000,
	};
	devA = applyHistoryAppended(devA, committed);
	devB = applyHistoryPage(devB, { sessionId: "s1", branchId: "main", entries: [committed], totalEntries: 1, hasMore: false });
	assert.equal(devA.activeTurn, null);
	assert.equal(devB.activeTurn, null);
	assert.equal(devA.entries[0].content, devB.entries[0].content);
});

test("role-gated Session Info hides debug sections and redacts secrets", () => {
	const raw = {
		sessionId: "s1",
		model: "roam-pro",
		effectivePrompt: "System prompt with Bearer sk-secret-1234567890",
		contextTokensUsed: 1200,
		contextWindowMax: 200000,
		compactionCount: 1,
		tools: ["shell", "files"],
		branches: ["main", "exp"],
		traceEntries: ["api_key=sk-proj-abcdef123456", "ok"],
	};
	assert.equal(canViewDebug("owner"), true);
	assert.equal(canViewDebug("viewer"), false);
	assert.equal(canViewDebug("none"), false);

	const viewerInfo = buildSessionInfo(raw, "viewer");
	assert.equal(viewerInfo.debugVisible, false);
	assert.equal(viewerInfo.effectivePrompt, undefined);
	assert.equal(viewerInfo.tools, undefined);
	assert.equal(viewerInfo.traceEntries, undefined);

	const ownerInfo = buildSessionInfo(raw, "owner");
	assert.equal(ownerInfo.debugVisible, true);
	assert.equal(ownerInfo.effectivePrompt?.includes("sk-secret-1234567890"), false);
	assert.equal(ownerInfo.traceEntries?.[0].includes("sk-proj-abcdef123456"), false);
	assert.ok(redactSensitiveText("password=hunter2").includes("[REDACTED]"));
});

test("branch and deep entry links round-trip and compute scroll offset", () => {
	const url = buildEntryLink({ sessionId: "s1", branchId: "alt", entryId: "entry-42" });
	const parsed = parseEntryLink(url);
	assert.deepEqual(parsed, { sessionId: "s1", branchId: "alt", entryId: "entry-42" });
	const entries = Array.from({ length: 100 }, (_, i) => ({ entryId: `entry-${i}`, branchId: "alt" }));
	const idx = resolveEntryIndex(entries, parsed);
	assert.equal(idx, 42);
	assert.ok(computeScrollOffsetForEntry(idx, 88, 360) > 3000);
});
