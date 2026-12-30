import assert from "node:assert/strict";
import test from "node:test";
import { docText } from "../src/markdown/articulated.ts";
import {
	addInlineComment,
	applyAgentMarkdownEdits,
	applyLocalTextEdit,
	applyRemoteOp,
	createMarkdownDocState,
	handoffCommentToAgent,
	restoreRevision,
	setDocumentRole,
	setOnlineState,
} from "../src/markdown/model.ts";
import { renderSafeMarkdownToNodes, verifySafeNodesInvariant } from "../src/markdown/sanitizer.ts";

function makeRng(seed) {
	let s = seed >>> 0;
	return () => {
		s = (Math.imul(1664525, s) + 1013904223) >>> 0;
		return s / 0x100000000;
	};
}

const SNIPPETS = [
	"alpha ",
	"beta ",
	"🚀",
	"🌍",
	"\n- item\n",
	"[x](javascript:alert(1)) ",
	"<script>x=1</script> ",
	"[ok](https://example.com) ",
	"gamma",
];

function assertStateInvariants(cur, seed, step) {
	for (let i = 0; i < cur.revisions.length; i++) {
		assert.equal(cur.revisions[i].rev, i + 1, `seed=${seed} step=${step} rev monotonic`);
	}
	for (const c of cur.comments) {
		if (c.currentQuote.length === 0) {
			assert.equal(c.status, "stale", `seed=${seed} step=${step} empty quote must be stale`);
		}
	}
	const nodes = renderSafeMarkdownToNodes(docText(cur.doc));
	assert.equal(verifySafeNodesInvariant(nodes), true, `seed=${seed} step=${step} preview sanitized`);
}

function runFuzzStep(cur, outQueue, inQueue, rng, step, commentSeqRef) {
	const action = Math.floor(rng() * 10);
	const text = docText(cur.doc);

	if (action <= 3) {
		const pos = Math.floor(rng() * (text.length + 1));
		const snippet = SNIPPETS[Math.floor(rng() * SNIPPETS.length)];
		const edited = applyLocalTextEdit(cur, text.slice(0, pos) + snippet + text.slice(pos), step);
		if (!edited.blocked) outQueue.push(...edited.outboundOps);
		return edited.state;
	}
	if (action === 4 && text.length > 4) {
		const from = Math.floor(rng() * (text.length - 2));
		const to = Math.min(text.length, from + 1 + Math.floor(rng() * 6));
		const edited = applyLocalTextEdit(cur, text.slice(0, from) + text.slice(to), step);
		outQueue.push(...edited.outboundOps);
		return edited.state;
	}
	if (action === 5 && inQueue.length > 0) {
		const idx = Math.floor(rng() * inQueue.length);
		const [op] = inQueue.splice(idx, 1);
		return applyRemoteOp(cur, op, step);
	}
	if (action === 6 && text.length >= 2) {
		const from = Math.floor(rng() * (text.length - 1));
		const to = Math.min(text.length, from + 1 + Math.floor(rng() * 5));
		commentSeqRef.value += 1;
		const added = addInlineComment(cur, { id: `c-${commentSeqRef.value}`, fromUtf16: from, toUtf16: to, body: "note", nowMs: step });
		if (!added.comment) return added.state;
		const h1 = handoffCommentToAgent(added.state, added.comment.id, step);
		const h2 = handoffCommentToAgent(h1.state, added.comment.id, step + 1);
		assert.equal(h2.created, false, "duplicate handoff must be idempotent");
		return h2.state;
	}
	if (action === 7) {
		const targetRev = 1 + Math.floor(rng() * cur.revisions.length);
		const prevLen = cur.revisions.length;
		const restored = restoreRevision(cur, targetRev, step);
		if (!restored.blocked) {
			assert.equal(restored.state.revisions.length, prevLen + 1, "restore must append monotonic revision");
			outQueue.push(...restored.outboundOps);
		}
		return restored.state;
	}
	if (action === 8) {
		const toggled = setOnlineState(cur, !cur.online);
		outQueue.push(...toggled.flushedOps);
		return toggled.state;
	}
	const toggledRole = setDocumentRole(cur, cur.role === "editor" ? "readonly" : "editor");
	if (toggledRole.role !== "editor" || !docText(toggledRole.doc).includes("Seed")) {
		return toggledRole;
	}
	const ag = applyAgentMarkdownEdits(toggledRole, [{ old: "Seed", new: "Root" }], "agent-fuzz", step);
	if (!ag.ok) return toggledRole;
	outQueue.push(...ag.outboundOps);
	return ag.state;
}

test("markdown articulated stateful fuzzer: 64 seeds, >= 16,000 ops, 0 invariant violations", () => {
	const SEEDS = 64;
	const OPS_PER_SEED = 260;
	let totalOps = 0;

	for (let seed = 1; seed <= SEEDS; seed++) {
		const rng = makeRng(seed * 7919 + 17);
		let rA = createMarkdownDocState({ docId: `f-${seed}`, title: "Fuzz", initialText: "Seed text here.\n", clientId: "A", clientName: "A" });
		let rB = createMarkdownDocState({ docId: `f-${seed}`, title: "Fuzz", initialText: "Seed text here.\n", clientId: "B", clientName: "B" });
		const inFlightAtoB = [];
		const inFlightBtoA = [];
		const commentSeqRef = { value: 0 };

		for (let step = 0; step < OPS_PER_SEED; step++) {
			totalOps++;
			if (rng() < 0.5) {
				rA = runFuzzStep(rA, inFlightAtoB, inFlightBtoA, rng, step, commentSeqRef);
				assertStateInvariants(rA, seed, step);
			} else {
				rB = runFuzzStep(rB, inFlightBtoA, inFlightAtoB, rng, step, commentSeqRef);
				assertStateInvariants(rB, seed, step);
			}
		}

		const recA = setOnlineState(rA, true);
		rA = recA.state;
		inFlightAtoB.push(...recA.flushedOps);
		const recB = setOnlineState(rB, true);
		rB = recB.state;
		inFlightBtoA.push(...recB.flushedOps);

		for (const op of inFlightAtoB) rB = applyRemoteOp(rB, op);
		for (const op of inFlightBtoA) rA = applyRemoteOp(rA, op);

		assert.equal(rA.doc.pendingOps.length, 0, `seed ${seed} rA pendingOps not empty`);
		assert.equal(rB.doc.pendingOps.length, 0, `seed ${seed} rB pendingOps not empty`);
		assert.equal(docText(rA.doc), docText(rB.doc), `seed ${seed} diverged`);
	}

	assert.ok(totalOps >= 16000, `expected >= 16000 ops, got ${totalOps}`);
	console.log(`markdown stateful fuzzer passed: ${SEEDS} seeds, ${totalOps} ops, 0 invariant violations`);
});
