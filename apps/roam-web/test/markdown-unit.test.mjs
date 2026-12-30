import assert from "node:assert/strict";
import test from "node:test";
import {
	anchorOf,
	applyArticulatedOp,
	buildDeleteOp,
	buildInsertOp,
	createArticulatedDoc,
	docText,
	placeOf,
} from "../src/markdown/articulated.ts";
import {
	addInlineComment,
	applyAgentMarkdownEdits,
	applyLocalTextEdit,
	applyRemoteOp,
	createMarkdownDocState,
	diffRevisions,
	handoffCommentToAgent,
	restoreRevision,
	setCompositionState,
	setDocumentRole,
	setFocusState,
	setOnlineState,
} from "../src/markdown/model.ts";
import { renderSafeMarkdownToNodes, sanitizeUrl, verifySafeNodesInvariant } from "../src/markdown/sanitizer.ts";

test("disjoint and overlapping simultaneous human + agent edits converge identically", () => {
	const base = "# Plan\n\nAlpha beta gamma.\n";
	let human = createMarkdownDocState({ docId: "d1", title: "Plan", initialText: base, clientId: "human-1", clientName: "Alice" });
	let agent = createMarkdownDocState({ docId: "d1", title: "Plan", initialText: base, clientId: "agent-1", clientName: "Agent" });

	const hEdit = applyLocalTextEdit(human, "# Plan\n\nAlpha [human] beta gamma.\n");
	human = hEdit.state;
	const aEdit = applyAgentMarkdownEdits(agent, [{ old: "gamma.", new: "gamma [agent]." }], "agent-1");
	assert.equal(aEdit.ok, true);
	agent = aEdit.state;

	for (const op of aEdit.outboundOps) human = applyRemoteOp(human, op);
	for (const op of hEdit.outboundOps) agent = applyRemoteOp(agent, op);

	assert.equal(docText(human.doc), docText(agent.doc));
	assert.ok(docText(human.doc).includes("[human]"));
	assert.ok(docText(human.doc).includes("[agent]"));
});

test("out-of-order op delivery buffers causal dependencies and converges", () => {
	let a = createArticulatedDoc("Hello", "seed");
	let b = createArticulatedDoc("Hello", "seed");

	const ins1 = buildInsertOp(a, 5, " world", "alice", "human");
	a = ins1.doc;
	const ins2 = buildInsertOp(a, 11, "!", "alice", "human");
	a = ins2.doc;
	const del1 = buildDeleteOp(a, 0, 5, "alice", "human");
	a = del1.doc;

	assert.ok(ins1.op && ins2.op && del1.op);

	const r2 = applyArticulatedOp(b, ins2.op);
	assert.equal(r2.buffered, true);
	b = r2.doc;
	const r3 = applyArticulatedOp(b, del1.op);
	b = r3.doc;
	const r1 = applyArticulatedOp(b, ins1.op);
	b = r1.doc;

	assert.equal(b.pendingOps.length, 0);
	assert.equal(docText(b), docText(a));
	assert.equal(docText(b), " world!");
});

test("UTF-16 surrogate pairs and emoji preserve intact characters and anchor ranges", () => {
	const initial = "Hi 🚀 launch 🌍 now";
	let state = createMarkdownDocState({ docId: "emoji", title: "Emoji", initialText: initial, clientId: "u1", clientName: "U1" });

	const earthIdx = initial.indexOf("🌍");
	const added = addInlineComment(state, {
		id: "c-emoji",
		fromUtf16: earthIdx,
		toUtf16: earthIdx + "🌍".length,
		body: "Check planet emoji",
	});
	state = added.state;
	assert.equal(added.comment?.status, "active");
	assert.equal(added.comment?.currentQuote, "🌍");

	const edited = applyLocalTextEdit(state, "Hi 🚀🎉 launch 🌍 now");
	state = edited.state;
	assert.equal(docText(state.doc), "Hi 🚀🎉 launch 🌍 now");
	assert.equal(state.comments[0]?.status, "active");
	assert.equal(state.comments[0]?.currentQuote, "🌍");
});

test("IME composition defers remote ops until compositionEnd", () => {
	let s = createMarkdownDocState({ docId: "ime", title: "IME", initialText: "abc", clientId: "u1", clientName: "U1" });
	let peer = createMarkdownDocState({ docId: "ime", title: "IME", initialText: "abc", clientId: "u2", clientName: "U2" });

	s = setCompositionState(s, true);
	const peerEdit = applyLocalTextEdit(peer, "abcXYZ");
	peer = peerEdit.state;

	for (const op of peerEdit.outboundOps) {
		s = applyRemoteOp(s, op);
	}
	assert.equal(docText(s.doc), "abc");
	assert.equal(s.deferredRemoteOps.length, 1);

	s = setCompositionState(s, false);
	assert.equal(docText(s.doc), "abcXYZ");
	assert.equal(s.deferredRemoteOps.length, 0);
});

test("articulated anchor tracks drift and transitions explicitly to stale on deletion", () => {
	let s = createMarkdownDocState({
		docId: "anc",
		title: "Anchors",
		initialText: "Intro target-phrase outro",
		clientId: "u1",
		clientName: "U1",
	});
	const start = docText(s.doc).indexOf("target-phrase");
	const added = addInlineComment(s, {
		id: "c1",
		fromUtf16: start,
		toUtf16: start + "target-phrase".length,
		body: "Tighten wording",
	});
	s = added.state;
	assert.equal(s.comments[0]?.status, "active");

	s = applyLocalTextEdit(s, "Longer prefix Intro target-phrase outro").state;
	assert.equal(s.comments[0]?.status, "active");
	assert.equal(s.comments[0]?.currentQuote, "target-phrase");

	s = applyLocalTextEdit(s, "Longer prefix Intro  outro").state;
	assert.equal(s.comments[0]?.status, "stale");
	assert.equal(s.comments[0]?.staleReason, "deleted");

	const foreignAnchor = anchorOf(createArticulatedDoc("abc", "other", "other-lineage"), 0, 2);
	assert.ok(foreignAnchor);
	assert.equal(placeOf(s.doc, foreignAnchor).kind, "unknown");
});

test("idempotent conversation handoff creates exactly one linked message per comment", () => {
	let s = createMarkdownDocState({ docId: "ho", title: "Spec", initialText: "Line one\nLine two", clientId: "u1", clientName: "U1" });
	s = addInlineComment(s, { id: "c-ho", fromUtf16: 0, toUtf16: 8, body: "Please clarify" }).state;

	const first = handoffCommentToAgent(s, "c-ho", 1000);
	assert.equal(first.created, true);
	s = first.state;

	const second = handoffCommentToAgent(s, "c-ho", 2000);
	assert.equal(second.created, false);
	assert.equal(second.message?.messageId, first.message?.messageId);
	assert.equal(second.state.handoffMessages.length, 1);
	assert.ok(first.message?.xmlPayload.includes("<document-comments"));
	assert.ok(first.message?.xmlPayload.includes("<quote>Line one</quote>"));
});

test("history compare and non-destructive restore append monotonic revisions", () => {
	let s = createMarkdownDocState({ docId: "hist", title: "Hist", initialText: "v1 text", clientId: "u1", clientName: "U1" });
	s = applyLocalTextEdit(s, "v2 text").state;
	s = applyLocalTextEdit(s, "v3 text").state;
	assert.equal(s.revisions.length, 3);

	const diff = diffRevisions(s.revisions[0].text, s.revisions[2].text);
	assert.ok(diff.some((d) => d.kind === "remove" && d.text === "v1 text"));
	assert.ok(diff.some((d) => d.kind === "add" && d.text === "v3 text"));

	const restored = restoreRevision(s, 1);
	assert.equal(restored.blocked, false);
	s = restored.state;
	assert.equal(docText(s.doc), "v1 text");
	assert.equal(s.revisions.length, 4);
	assert.equal(s.revisions[3]?.restoredFromRev, 1);
	assert.equal(s.revisions[1]?.text, "v2 text");
	assert.equal(s.revisions[2]?.text, "v3 text");
});

test("offline queue buffers edits and read-only blocks local edits while applying remote ops", () => {
	let a = createMarkdownDocState({ docId: "off", title: "Off", initialText: "Base", clientId: "a", clientName: "A" });
	let b = createMarkdownDocState({ docId: "off", title: "Off", initialText: "Base", clientId: "b", clientName: "B" });

	a = setOnlineState(a, false).state;
	const offEdit = applyLocalTextEdit(a, "Base + offline");
	a = offEdit.state;
	assert.equal(offEdit.outboundOps.length, 0);
	assert.equal(a.offlineQueue.length, 1);

	b = setDocumentRole(b, "readonly");
	const blocked = applyLocalTextEdit(b, "Should not apply");
	assert.equal(blocked.blocked, true);
	assert.equal(docText(blocked.state.doc), "Base");

	const reconnected = setOnlineState(a, true);
	a = reconnected.state;
	assert.equal(reconnected.flushedOps.length, 1);
	for (const op of reconnected.flushedOps) {
		b = applyRemoteOp(b, op);
	}
	assert.equal(docText(b.doc), "Base + offline");

	assert.equal(b.needsFocusReconcile, true);
	b = setFocusState(b, true);
	assert.equal(b.needsFocusReconcile, false);
});

test("markdown preview sanitizer blocks malicious URLs and raw HTML/script payloads", () => {
	assert.equal(sanitizeUrl("javascript:alert(1)"), null);
	assert.equal(sanitizeUrl("  JaVaScRiPt:alert(1)"), null);
	assert.equal(sanitizeUrl("data:text/html,<script>alert(1)</script>"), null);
	assert.equal(sanitizeUrl("vbscript:msgbox(1)"), null);
	assert.equal(sanitizeUrl("//evil.example/x"), null);
	assert.equal(sanitizeUrl("https://example.com/docs"), "https://example.com/docs");
	assert.equal(sanitizeUrl("mailto:dev@example.com"), "mailto:dev@example.com");
	assert.equal(sanitizeUrl("/relative/path"), "/relative/path");

	const malicious = [
		"# Title",
		"[click](javascript:alert(1))",
		"[data](data:text/html;base64,PHNjcmlwdD4=)",
		"<script>window.__xss=1</script>",
		'<iframe src="https://evil.example"></iframe>',
		'<img src=x onerror="alert(1)">',
		"[safe](https://example.com)",
	].join("\n\n");

	const nodes = renderSafeMarkdownToNodes(malicious);
	assert.equal(verifySafeNodesInvariant(nodes), true);
	const serialized = JSON.stringify(nodes);
	assert.ok(!serialized.includes('"href":"javascript:'));
	assert.ok(!serialized.includes('"href":"data:'));
	assert.ok(serialized.includes('"href":"https://example.com"'));
	assert.ok(serialized.includes("[blocked-link:"));
});
