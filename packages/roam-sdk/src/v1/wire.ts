import { deflateRawSync, inflateRawSync } from "node:zlib";
import {
	CAUSE_KINDS,
	CARRIER_MAX_KEYS,
	CHAIN_MAX,
	CHORD_ERROR_REASONS,
	DEFAULT_PART_DECODED_LIMIT,
	DEFAULT_PART_WIRE_LIMIT,
	FLAG_OLD_OR_EVENT_ACK,
	FLAG_ORIGIN,
	FLAG_TRACE,
	HOLD_FLAGS_ALL,
	HOLD_FLAG_CHAIN,
	HOLD_FLAG_FOLLOWS,
	HOLD_FLAG_INCARNATION,
	HOLD_FLAG_LIMIT,
	HOLD_FLAG_PRINCIPAL,
	HOLD_FLAG_REBIND,
	KIND_MASK,
	MAX_SAFE_JS_INT,
	NAME_LENGTH,
	PAYLOAD_PRESENT,
	PAYLOAD_SEGMENTS,
	PROTOCOL_VERSION,
	RETRY_HOPS_MAX,
	WireCodecError,
	type BoundEntry,
	type CallMessage,
	type ChordErrorCode,
	type ChordErrorJson,
	type ChordErrorReason,
	type ChordFrame,
	type ChordMessage,
	type EventEntry,
	type FailedMember,
	type HelloMessage,
	type HoldMessage,
	type ResultMessage,
	type StateEntry,
	type TraceCarrier,
	type WireError,
	type WirePart,
} from "./wire-types.ts";

export * from "./wire-types.ts";

const UTF8_ENC = new TextEncoder();
const UTF8_DEC = new TextDecoder("utf-8", { fatal: true });
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const FINGERPRINT_RE = /^[0-9a-f]{16}$/;
const TRACE_KEY_RE = /^[\x21-\x7e]{1,256}$/;
const TRACE_VAL_RE = /^[\x20-\x7e]{0,256}$/;

function invalidArgs(kind: string, message: string): WireCodecError {
	return new WireCodecError("invalid", "args", kind, message);
}

export class ChordError extends Error {
	readonly code: ChordErrorCode;
	readonly reason: ChordErrorReason | undefined;
	readonly details: unknown;

	constructor(init: ChordErrorJson) {
		validateChordError(init);
		super(init.message);
		this.name = "ChordError";
		this.code = init.code;
		this.reason = init.reason;
		this.details = init.details;
	}

	toJSON(): ChordErrorJson {
		return {
			code: this.code,
			...(this.reason === undefined ? {} : { reason: this.reason }),
			message: this.message,
			...(this.details === undefined ? {} : { details: this.details }),
		};
	}
}

export function validateChordError(err: unknown): asserts err is ChordErrorJson {
	if (typeof err !== "object" || err === null || Array.isArray(err)) {
		throw invalidArgs("invalid_schema", "chord error must be an object");
	}
	const rec = err as Record<string, unknown>;
	if (typeof rec.code !== "string" || !Object.hasOwn(CHORD_ERROR_REASONS, rec.code)) {
		throw invalidArgs("invalid_error_pairing", `unknown chord error code '${String(rec.code)}'`);
	}
	if (typeof rec.message !== "string") {
		throw invalidArgs("invalid_schema", "chord error message must be a string");
	}
	const code = rec.code as ChordErrorCode;
	const allowed = CHORD_ERROR_REASONS[code] as readonly string[];
	if (rec.reason === undefined) {
		if (code === "invalid") throw invalidArgs("invalid_error_pairing", "code 'invalid' requires a reason");
		return;
	}
	if (typeof rec.reason !== "string" || !allowed.includes(rec.reason)) {
		throw invalidArgs("invalid_error_pairing", `code '${code}' does not accept reason '${String(rec.reason)}'`);
	}
}

export function validateWireError(err: unknown): asserts err is WireError {
	if (typeof err !== "object" || err === null || Array.isArray(err)) {
		throw invalidArgs("invalid_schema", "wire error must be an object");
	}
	const rec = err as Record<string, unknown>;
	if (rec.kind === "chord") {
		validateChordError(rec.error);
		return;
	}
	if (rec.kind === "plugin" && typeof rec.code === "string" && typeof rec.message === "string") return;
	throw invalidArgs("invalid_schema", "wire error must have kind 'chord' or 'plugin'");
}

export function deflateRaw(bytes: Uint8Array): Uint8Array {
	try {
		return new Uint8Array(deflateRawSync(bytes, { level: 1 }));
	} catch (err) {
		throw invalidArgs("invalid_deflate", `raw deflate failed: ${String(err)}`);
	}
}

export function inflateRawBounded(bytes: Uint8Array, limit = DEFAULT_PART_DECODED_LIMIT): Uint8Array {
	try {
		const out = new Uint8Array(inflateRawSync(bytes, { maxOutputLength: limit }));
		if (out.byteLength > limit) {
			throw new WireCodecError("too_large", "part", "limit_exceeded", `inflated part exceeds limit ${limit}`);
		}
		return out;
	} catch (err) {
		if (err instanceof WireCodecError) throw err;
		const code = (err as { code?: string })?.code;
		if (code === "ERR_BUFFER_TOO_LARGE" || code === "ERR_OUT_OF_RANGE") {
			throw new WireCodecError("too_large", "part", "limit_exceeded", `inflated part exceeds limit ${limit}`);
		}
		throw invalidArgs("invalid_deflate", `raw deflate corrupt: ${String(err)}`);
	}
}

export function openPartJson(part: WirePart, limits: { wire?: number; decoded?: number } = {}): unknown {
	const wireLimit = limits.wire ?? DEFAULT_PART_WIRE_LIMIT;
	const decodedLimit = limits.decoded ?? DEFAULT_PART_DECODED_LIMIT;
	if (part.bytes.byteLength > wireLimit) {
		throw new WireCodecError("too_large", "part", "limit_exceeded", `part wire size exceeds ${wireLimit}`);
	}
	const raw = part.codec === "deflated" ? inflateRawBounded(part.bytes, decodedLimit) : part.bytes;
	if (raw.byteLength > decodedLimit) {
		throw new WireCodecError("too_large", "part", "limit_exceeded", `part decoded size exceeds ${decodedLimit}`);
	}
	return parseStrictJson(raw);
}

function parseStrictJson(raw: Uint8Array): unknown {
	let text: string;
	try {
		text = UTF8_DEC.decode(raw);
	} catch (err) {
		throw invalidArgs("invalid_utf8", `invalid UTF-8: ${String(err)}`);
	}
	try {
		return JSON.parse(text);
	} catch (err) {
		throw invalidArgs("invalid_json", `invalid JSON: ${String(err)}`);
	}
}

export function validateSegmentRefs(value: unknown, segmentCount: number): void {
	if (typeof value !== "object" || value === null) return;
	if (Array.isArray(value)) {
		for (const item of value) validateSegmentRefs(item, segmentCount);
		return;
	}
	const rec = value as Record<string, unknown>;
	if (Object.hasOwn(rec, "$bytes")) {
		const idx = rec.$bytes;
		if (Object.keys(rec).length !== 1 || typeof idx !== "number" || !Number.isInteger(idx) || idx < 0 || idx >= segmentCount) {
			throw invalidArgs("malformed_segment_ref", `$bytes index out of range for ${segmentCount} segment(s)`);
		}
		return;
	}
	for (const child of Object.values(rec)) validateSegmentRefs(child, segmentCount);
}

export function encodeHex(bytes: Uint8Array): string {
	let out = "";
	for (let i = 0; i < bytes.byteLength; i++) {
		out += bytes[i]!.toString(16).padStart(2, "0");
	}
	return out;
}

export function decodeHex(hex: string): Uint8Array {
	const trimmed = hex.trim();
	if (trimmed.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(trimmed)) {
		throw invalidArgs("invalid_hex", "hex input must be even-length hexadecimal");
	}
	const out = new Uint8Array(trimmed.length / 2);
	for (let i = 0; i < out.byteLength; i++) {
		out[i] = Number.parseInt(trimmed.slice(i * 2, i * 2 + 2), 16);
	}
	return out;
}

function checkInt(value: number, field: string, min = 0, max = MAX_SAFE_JS_INT): void {
	if (!Number.isInteger(value) || value < min || value > max) {
		throw invalidArgs("invalid_schema", `${field} must be an integer in ${min}..=${max}`);
	}
}

function checkPrincipal(value: unknown): void {
	if (typeof value !== "object" || value === null || Array.isArray(value) || typeof (value as Record<string, unknown>).kind !== "string") {
		throw invalidArgs("invalid_schema", "principal must be an object with a string 'kind' field");
	}
}

function checkTrace(trace: unknown): void {
	if (typeof trace !== "object" || trace === null || Array.isArray(trace)) {
		throw invalidArgs("invalid_schema", "trace carrier must be a JSON object");
	}
	const entries = Object.entries(trace as Record<string, unknown>);
	if (entries.length > CARRIER_MAX_KEYS) throw invalidArgs("limit_exceeded", "trace carrier exceeds max keys");
	for (const [k, v] of entries) {
		if (!TRACE_KEY_RE.test(k) || typeof v !== "string" || !TRACE_VAL_RE.test(v)) {
			throw invalidArgs("invalid_schema", "trace carrier entries must be bounded printable ASCII");
		}
	}
}

function checkUuid(value: string, field: string): void {
	if (!UUID_RE.test(value)) throw invalidArgs("invalid_uuid", `invalid UUID in ${field}`);
}

class BinaryWriter {
	#chunks: number[] = [];

	byte(b: number): void {
		this.#chunks.push(b & 0xff);
	}

	raw(bytes: Uint8Array): void {
		for (let i = 0; i < bytes.byteLength; i++) this.#chunks.push(bytes[i]!);
	}

	varint(value: number): void {
		if (!Number.isInteger(value) || value < 0 || value > MAX_SAFE_JS_INT) {
			throw invalidArgs("malformed_varint", `invalid varint ${value}`);
		}
		let rest = value;
		while (rest >= 0x80) {
			this.#chunks.push((rest % 0x80) | 0x80);
			rest = Math.floor(rest / 0x80);
		}
		this.#chunks.push(rest);
	}

	str(text: string): void {
		const bytes = UTF8_ENC.encode(text);
		this.varint(bytes.byteLength);
		this.raw(bytes);
	}

	json(value: unknown): void {
		this.str(JSON.stringify(value) ?? "null");
	}

	part(part: WirePart): void {
		this.varint(part.bytes.byteLength * 2 + (part.codec === "deflated" ? 1 : 0));
		this.raw(part.bytes);
	}

	indexes(list: readonly number[]): void {
		this.varint(list.length);
		for (const item of list) this.varint(item);
	}

	hexFixed(hex: string, byteLen: number): void {
		if (hex.length !== byteLen * 2 || !/^[0-9a-f]+$/.test(hex)) {
			throw invalidArgs("invalid_hex", `expected ${byteLen} bytes lowercase hex`);
		}
		this.raw(decodeHex(hex));
	}

	uuid(text: string): void {
		checkUuid(text, "uuid");
		this.raw(decodeHex(text.replaceAll("-", "")));
	}

	payload(part: WirePart | undefined, segments: readonly Uint8Array[] | undefined): void {
		if (part === undefined) {
			this.varint(0);
			return;
		}
		this.varint(segments === undefined ? PAYLOAD_PRESENT : PAYLOAD_PRESENT | PAYLOAD_SEGMENTS);
		this.part(part);
		if (segments === undefined) return;
		this.varint(segments.length);
		for (const seg of segments) this.varint(seg.byteLength);
		for (const seg of segments) this.raw(seg);
	}

	failedEntries(failed: readonly FailedMember[]): void {
		for (const f of failed) {
			this.varint(f.member);
			this.json(f.error);
		}
	}

	finish(): Uint8Array {
		return new Uint8Array(this.#chunks);
	}
}

class BinaryReader {
	readonly #bytes: Uint8Array;
	#offset = 0;

	constructor(bytes: Uint8Array) {
		this.#bytes = bytes;
	}

	get remaining(): number {
		return this.#bytes.byteLength - this.#offset;
	}

	byte(): number {
		if (this.#offset >= this.#bytes.byteLength) throw invalidArgs("truncated_frame", "unexpected end of Chord frame");
		return this.#bytes[this.#offset++]!;
	}

	varint(): number {
		let value = 0;
		let scale = 1;
		for (let step = 1; step <= 8; step++) {
			const b = this.byte();
			value += (b & 0x7f) * scale;
			if (value > MAX_SAFE_JS_INT) throw invalidArgs("malformed_varint", "varint exceeds MAX_SAFE_JS_INT");
			if (b < 0x80) return value;
			scale *= 0x80;
		}
		throw invalidArgs("malformed_varint", "varint exceeds 8-byte limit");
	}

	checkedCount(n: number): number {
		if (n > this.remaining) throw invalidArgs("truncated_frame", "count exceeds remaining bytes");
		return n;
	}

	raw(len: number): Uint8Array {
		this.checkedCount(len);
		const out = this.#bytes.slice(this.#offset, this.#offset + len);
		this.#offset += len;
		return out;
	}

	str(): string {
		const raw = this.raw(this.varint());
		try {
			return UTF8_DEC.decode(raw);
		} catch (err) {
			throw invalidArgs("invalid_utf8", `invalid UTF-8: ${String(err)}`);
		}
	}

	json(): unknown {
		return parseStrictJson(this.raw(this.varint()));
	}

	part(): WirePart {
		const prefix = this.varint();
		const bytes = this.raw(Math.floor(prefix / 2));
		return prefix % 2 === 1 ? { codec: "deflated", bytes } : { codec: "plain", bytes };
	}

	list<T>(fn: () => T): T[] {
		const count = this.checkedCount(this.varint());
		const out: T[] = [];
		for (let i = 0; i < count; i++) out.push(fn());
		return out;
	}

	varintList(): number[] {
		return this.list(() => this.varint());
	}

	fingerprint(): string {
		return encodeHex(this.raw(8));
	}

	uuid(): string {
		const h = encodeHex(this.raw(16));
		return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
	}

	payload(): { part?: WirePart; segments?: Uint8Array[] } {
		const flags = this.varint();
		if (flags === 0) return {};
		if (flags !== PAYLOAD_PRESENT && flags !== (PAYLOAD_PRESENT | PAYLOAD_SEGMENTS)) {
			throw invalidArgs("invalid_flags", `unknown payload flags ${flags}`);
		}
		const part = this.part();
		if (flags === PAYLOAD_PRESENT) return { part };
		const lengths = this.varintList();
		return { part, segments: lengths.map((len) => this.raw(len)) };
	}

	failedEntries(count: number): FailedMember[] {
		this.checkedCount(count);
		const out: FailedMember[] = [];
		for (let i = 0; i < count; i++) out.push({ member: this.varint(), error: this.json() as WireError });
		return out;
	}

	expectEnd(): void {
		if (this.#offset !== this.#bytes.byteLength) {
			throw invalidArgs("trailing_bytes", `${this.remaining} trailing byte(s) after Chord frame`);
		}
	}
}

type KindCodec<M extends ChordMessage = ChordMessage> = {
	readonly byte: number;
	readonly allowsOrigin: boolean;
	readonly allowsTrace: boolean;
	readonly validate: (m: M) => void;
	readonly encode: (m: M, w: BinaryWriter) => void;
	readonly decode: (r: BinaryReader, hasOld: boolean) => M;
};

function checkChain(chain: readonly string[]): void {
	if (chain.length > CHAIN_MAX) throw invalidArgs("limit_exceeded", "hold.chain exceeds CHAIN_MAX");
	for (const u of chain) checkUuid(u, "hold.chain");
}

function checkFollows(follows: { readonly members: readonly number[]; readonly n: number }): void {
	checkInt(follows.n, "hold.follows.n");
	for (const x of follows.members) checkInt(x, "hold.follows.members");
}

function validateHoldOptionals(m: HoldMessage): void {
	if (m.principal !== undefined) checkPrincipal(m.principal);
	if (m.incarnation !== undefined) checkUuid(m.incarnation, "hold.incarnation");
	if (m.chain !== undefined) checkChain(m.chain);
	if (m.limit !== undefined) checkInt(m.limit, "hold.limit");
	if (m.follows !== undefined) checkFollows(m.follows);
}

function encodeHold(m: HoldMessage, w: BinaryWriter): void {
	w.varint(m.hold);
	w.str(m.type);
	w.varint(m.version);
	w.hexFixed(m.fingerprint, 8);
	w.part(m.params);
	w.str(m.address.kind);
	w.json(m.address.params);
	const flags =
		(m.principal !== undefined ? HOLD_FLAG_PRINCIPAL : 0) |
		(m.incarnation !== undefined ? HOLD_FLAG_INCARNATION : 0) |
		(m.chain !== undefined ? HOLD_FLAG_CHAIN : 0) |
		(m.limit !== undefined ? HOLD_FLAG_LIMIT : 0) |
		(m.follows !== undefined ? HOLD_FLAG_FOLLOWS : 0) |
		(m.rebind === true ? HOLD_FLAG_REBIND : 0);
	w.byte(flags);
	if (m.principal !== undefined) w.json(m.principal);
	if (m.incarnation !== undefined) w.uuid(m.incarnation);
	if (m.chain !== undefined) {
		w.varint(m.chain.length);
		for (const u of m.chain) w.uuid(u);
	}
	if (m.limit !== undefined) w.varint(m.limit);
	if (m.follows !== undefined) {
		w.indexes(m.follows.members);
		w.varint(m.follows.n);
	}
}

function decodeHold(r: BinaryReader): HoldMessage {
	const hold = r.varint();
	const type = r.str();
	const version = r.varint();
	const fingerprint = r.fingerprint();
	const params = r.part();
	const address = { kind: r.str(), params: r.json() };
	const flags = r.byte();
	if (flags > HOLD_FLAGS_ALL) throw invalidArgs("invalid_flags", `unknown hold flags 0x${flags.toString(16)}`);
	return {
		kind: "hold",
		hold,
		type,
		version,
		fingerprint,
		params,
		address,
		...(flags & HOLD_FLAG_PRINCIPAL ? { principal: r.json() as Record<string, unknown> } : {}),
		...(flags & HOLD_FLAG_INCARNATION ? { incarnation: r.uuid() } : {}),
		...(flags & HOLD_FLAG_CHAIN ? { chain: r.list(() => r.uuid()) } : {}),
		...(flags & HOLD_FLAG_LIMIT ? { limit: r.varint() } : {}),
		...(flags & HOLD_FLAG_FOLLOWS ? { follows: { members: r.varintList(), n: r.varint() } } : {}),
		...(flags & HOLD_FLAG_REBIND ? { rebind: true } : {}),
	};
}

function encodeBoundEntry(e: BoundEntry, w: BinaryWriter): void {
	w.varint(e.hold);
	w.indexes(e.granted);
	w.varint(e.members.length);
	for (const bm of e.members) {
		w.varint(bm.member);
		w.part(bm.value);
	}
	w.varint(e.failed.length * 2 + (e.follows === undefined ? 0 : 1));
	w.failedEntries(e.failed);
	if (e.follows !== undefined) w.varint(e.follows);
}

function decodeBoundEntry(r: BinaryReader): BoundEntry {
	const hold = r.varint();
	const granted = r.varintList();
	const members = r.list(() => ({ member: r.varint(), value: r.part() }));
	const flags = r.varint();
	const failed = r.failedEntries(Math.floor(flags / 2));
	const follows = (flags & 1) !== 0 ? r.varint() : undefined;
	return { hold, granted, members, failed, ...(follows === undefined ? {} : { follows }) };
}

function encodeStateEntry(e: StateEntry, w: BinaryWriter): void {
	w.varint(e.hold);
	w.varint(e.members.length);
	for (const sm of e.members) {
		w.varint(sm.member);
		w.part(sm.ops);
	}
	w.varint(e.failed.length * 4 + (e.retired.length > 0 ? 1 : 0) + (e.fresh.length > 0 ? 2 : 0));
	w.failedEntries(e.failed);
	if (e.retired.length > 0) w.indexes(e.retired);
	if (e.fresh.length > 0) {
		w.varint(e.fresh.length);
		for (const fr of e.fresh) {
			w.varint(fr.member);
			w.varint(fr.n);
		}
	}
}

function decodeStateEntry(r: BinaryReader): StateEntry {
	const hold = r.varint();
	const members = r.list(() => ({ member: r.varint(), ops: r.part() }));
	const flags = r.varint();
	const failed = r.failedEntries(Math.floor(flags / 4));
	const retired = (flags & 1) !== 0 ? r.varintList() : [];
	const fresh = (flags & 2) !== 0 ? r.list(() => ({ member: r.varint(), n: r.varint() })) : [];
	return { hold, members, failed, retired, fresh };
}

const noop = (): void => {};

const KIND_CODECS: { [K in ChordMessage["kind"]]: KindCodec<Extract<ChordMessage, { kind: K }>> } = {
	hello: {
		byte: 0x00,
		allowsOrigin: false,
		allowsTrace: false,
		validate: (m: HelloMessage) => {
			if (m.protocol !== PROTOCOL_VERSION) {
				throw new WireCodecError(
					"contract_mismatch",
					undefined,
					"unsupported_protocol_version",
					`unsupported Chord protocol version: expected ${PROTOCOL_VERSION}, got ${m.protocol}`,
				);
			}
			checkUuid(m.incarnation, "hello.incarnation");
			if (m.calls !== undefined) checkInt(m.calls, "hello.calls", 1);
		},
		encode: (m, w) => {
			w.varint(m.protocol);
			w.uuid(m.incarnation);
			w.varint(m.calls ?? 0);
		},
		decode: (r) => {
			const protocol = r.varint();
			const incarnation = r.uuid();
			const calls = r.varint();
			return { kind: "hello", protocol, incarnation, ...(calls === 0 ? {} : { calls }) };
		},
	},
	hold: {
		byte: 0x01,
		allowsOrigin: true,
		allowsTrace: true,
		validate: (m) => {
			checkInt(m.hold, "hold");
			if (m.type.length > NAME_LENGTH || m.address.kind.length > NAME_LENGTH) {
				throw invalidArgs("limit_exceeded", `name exceeds NAME_LENGTH (${NAME_LENGTH})`);
			}
			checkInt(m.version, "hold.version", 1);
			if (!FINGERPRINT_RE.test(m.fingerprint)) throw invalidArgs("invalid_hex", "invalid fingerprint");
			validateHoldOptionals(m);
		},
		encode: encodeHold,
		decode: decodeHold,
	},
	release: {
		byte: 0x02,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => checkInt(m.hold, "release.hold"),
		encode: (m, w) => w.varint(m.hold),
		decode: (r) => ({ kind: "release", hold: r.varint() }),
	},
	call: {
		byte: 0x03,
		allowsOrigin: true,
		allowsTrace: true,
		validate: (m: CallMessage) => {
			checkInt(m.call, "call.call");
			checkInt(m.hold, "call.hold");
			checkInt(m.method, "call.method");
			if (m.args === undefined && m.segments !== undefined) {
				throw invalidArgs("invalid_schema", "call.segments requires args");
			}
		},
		encode: (m, w) => {
			w.varint(m.call);
			w.varint(m.hold);
			w.varint(m.method);
			w.payload(m.args, m.segments);
		},
		decode: (r, hasOld) => {
			const call = r.varint();
			const hold = r.varint();
			const method = r.varint();
			const p = r.payload();
			return {
				kind: "call",
				call,
				hold,
				method,
				...(p.part === undefined ? {} : { args: p.part }),
				...(p.segments === undefined ? {} : { segments: p.segments }),
				...(hasOld ? { old: true } : {}),
			};
		},
	},
	abort: {
		byte: 0x04,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => checkInt(m.call, "abort.call"),
		encode: (m, w) => w.varint(m.call),
		decode: (r) => ({ kind: "abort", call: r.varint() }),
	},
	bound: {
		byte: 0x05,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			for (const e of m.holds) {
				checkInt(e.hold, "bound.hold");
				for (const f of e.failed) validateWireError(f.error);
			}
		},
		encode: (m, w) => {
			w.varint(m.holds.length);
			for (const e of m.holds) encodeBoundEntry(e, w);
		},
		decode: (r) => ({ kind: "bound", holds: r.list(() => decodeBoundEntry(r)) }),
	},
	state: {
		byte: 0x06,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			for (const e of m.holds) {
				checkInt(e.hold, "state.hold");
				for (const f of e.failed) validateWireError(f.error);
			}
		},
		encode: (m, w) => {
			w.varint(m.holds.length);
			for (const e of m.holds) encodeStateEntry(e, w);
		},
		decode: (r) => ({ kind: "state", holds: r.list(() => decodeStateEntry(r)) }),
	},
	failed: {
		byte: 0x07,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			checkInt(m.hold, "failed.hold");
			validateWireError(m.cause.error);
			if (m.retryIn !== undefined) checkInt(m.retryIn, "failed.retryIn");
		},
		encode: (m, w) => {
			w.varint(m.hold);
			w.byte(CAUSE_KINDS.indexOf(m.cause.kind));
			w.json(m.cause.error);
			w.varint(m.retryIn === undefined ? 0 : m.retryIn + 1);
		},
		decode: (r) => {
			const hold = r.varint();
			const causeKind = CAUSE_KINDS[r.byte()];
			if (causeKind === undefined) throw invalidArgs("unknown_kind", "unknown failure cause kind");
			const error = r.json() as WireError;
			const retryRaw = r.varint();
			return { kind: "failed", hold, cause: { kind: causeKind, error }, ...(retryRaw === 0 ? {} : { retryIn: retryRaw - 1 }) };
		},
	},
	result: {
		byte: 0x08,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m: ResultMessage) => {
			checkInt(m.call, "result.call");
			if (m.value === undefined && m.segments !== undefined) {
				throw invalidArgs("invalid_schema", "result.segments requires value");
			}
		},
		encode: (m, w) => {
			w.varint(m.call);
			w.payload(m.value, m.segments);
		},
		decode: (r) => {
			const call = r.varint();
			const p = r.payload();
			return {
				kind: "result",
				call,
				...(p.part === undefined ? {} : { value: p.part }),
				...(p.segments === undefined ? {} : { segments: p.segments }),
			};
		},
	},
	error: {
		byte: 0x09,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			checkInt(m.call, "error.call");
			validateWireError(m.error);
		},
		encode: (m, w) => {
			w.varint(m.call);
			w.json(m.error);
		},
		decode: (r) => ({ kind: "error", call: r.varint(), error: r.json() as WireError }),
	},
	gone: {
		byte: 0x0a,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			checkInt(m.hold, "gone.hold");
			validateWireError(m.error);
		},
		encode: (m, w) => {
			w.varint(m.hold);
			w.json(m.error);
		},
		decode: (r) => ({ kind: "gone", hold: r.varint(), error: r.json() as WireError }),
	},
	retry: {
		byte: 0x0b,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			checkInt(m.hold, "retry.hold");
			checkInt(m.hops, "retry.hops", 1, RETRY_HOPS_MAX);
		},
		encode: (m, w) => {
			w.varint(m.hold);
			w.varint(m.hops);
		},
		decode: (r) => ({ kind: "retry", hold: r.varint(), hops: r.varint() }),
	},
	loading: {
		byte: 0x0c,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => checkInt(m.hold, "loading.hold"),
		encode: (m, w) => w.varint(m.hold),
		decode: (r) => ({ kind: "loading", hold: r.varint() }),
	},
	ack: {
		byte: 0x0d,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			if (m.events !== undefined) checkInt(m.events, "ack.events", 1);
		},
		encode: (m, w) => {
			if (m.events !== undefined) w.varint(m.events);
		},
		decode: (r, hasOld) => (hasOld ? { kind: "ack", events: r.varint() } : { kind: "ack" }),
	},
	closed: { byte: 0x0e, allowsOrigin: true, allowsTrace: false, validate: noop, encode: noop, decode: () => ({ kind: "closed" }) },
	ping: { byte: 0x0f, allowsOrigin: false, allowsTrace: false, validate: noop, encode: noop, decode: () => ({ kind: "ping" }) },
	pong: { byte: 0x10, allowsOrigin: false, allowsTrace: false, validate: noop, encode: noop, decode: () => ({ kind: "pong" }) },
	revoke: {
		byte: 0x11,
		allowsOrigin: false,
		allowsTrace: false,
		validate: noop,
		encode: (m, w) => w.json(m.revocation),
		decode: (r) => ({ kind: "revoke", revocation: r.json() }),
	},
	event: {
		byte: 0x12,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			for (const ev of m.events) {
				checkInt(ev.hold, "event.hold");
				checkInt(ev.member, "event.member");
				checkInt(ev.at, "event.at");
			}
		},
		encode: (m, w) => {
			w.varint(m.events.length);
			for (const ev of m.events) encodeEventEntry(ev, w);
		},
		decode: (r) => ({
			kind: "event",
			events: r.list(() => ({ hold: r.varint(), member: r.varint(), at: r.varint(), value: r.part() })),
		}),
	},
	follow: {
		byte: 0x13,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => {
			checkInt(m.hold, "follow.hold");
			checkInt(m.n, "follow.n");
		},
		encode: (m, w) => {
			w.varint(m.hold);
			w.indexes(m.members);
			w.varint(m.n);
		},
		decode: (r) => ({ kind: "follow", hold: r.varint(), members: r.varintList(), n: r.varint() }),
	},
	principal: {
		byte: 0x14,
		allowsOrigin: true,
		allowsTrace: false,
		validate: (m) => checkPrincipal(m.principal),
		encode: (m, w) => {
			w.indexes(m.holds);
			w.json(m.principal);
		},
		decode: (r) => ({ kind: "principal", holds: r.varintList(), principal: r.json() as Record<string, unknown> }),
	},
};

function encodeEventEntry(ev: EventEntry, w: BinaryWriter): void {
	w.varint(ev.hold);
	w.varint(ev.member);
	w.varint(ev.at);
	w.part(ev.value);
}

type ByteDecoder = { readonly byte: number; readonly decode: (r: BinaryReader, hasOld: boolean) => ChordMessage };
const CODEC_BY_BYTE: readonly ByteDecoder[] = Object.values(KIND_CODECS).sort((a, b) => a.byte - b.byte);

function dispatchValidate<K extends ChordMessage["kind"]>(message: Extract<ChordMessage, { kind: K }>): void {
	const codec: KindCodec<Extract<ChordMessage, { kind: K }>> = KIND_CODECS[message.kind];
	codec.validate(message);
}

function dispatchEncode<K extends ChordMessage["kind"]>(
	message: Extract<ChordMessage, { kind: K }>,
	w: BinaryWriter,
): void {
	const codec: KindCodec<Extract<ChordMessage, { kind: K }>> = KIND_CODECS[message.kind];
	codec.encode(message, w);
}

export function validateFrame(frame: ChordFrame): void {
	const codec = KIND_CODECS[frame.message.kind];
	if (frame.origin !== undefined) {
		checkInt(frame.origin, "origin", 1);
		if (!codec.allowsOrigin) throw invalidArgs("invalid_schema", `kind '${frame.message.kind}' must not carry origin`);
	} else if (frame.message.kind === "closed") {
		throw invalidArgs("invalid_schema", "closed message requires an origin >= 1");
	}
	if (frame.trace !== undefined) {
		if (!codec.allowsTrace) throw invalidArgs("invalid_schema", `kind '${frame.message.kind}' must not carry trace`);
		checkTrace(frame.trace);
	}
	dispatchValidate(frame.message);
}

export function encodeFrame(frame: ChordFrame): Uint8Array {
	validateFrame(frame);
	const codec = KIND_CODECS[frame.message.kind];
	const w = new BinaryWriter();
	const m = frame.message;
	const old = (m.kind === "call" && m.old === true) || (m.kind === "ack" && m.events !== undefined);
	const kindByte =
		codec.byte |
		(frame.origin !== undefined ? FLAG_ORIGIN : 0) |
		(frame.trace !== undefined ? FLAG_TRACE : 0) |
		(old ? FLAG_OLD_OR_EVENT_ACK : 0);
	w.byte(kindByte);
	if (frame.origin !== undefined) w.varint(frame.origin);
	if (frame.trace !== undefined) w.json(frame.trace);
	dispatchEncode(m, w);
	return w.finish();
}

export function decodeFrame(bytes: Uint8Array): ChordFrame {
	const r = new BinaryReader(bytes);
	const byte = r.byte();
	const rawKind = byte & KIND_MASK;
	const hasOld = (byte & FLAG_OLD_OR_EVENT_ACK) !== 0;
	const codec = CODEC_BY_BYTE[rawKind];
	if (codec === undefined || (hasOld && rawKind !== 0x03 && rawKind !== 0x0d)) {
		throw invalidArgs("unknown_kind", `unknown Chord wire kind byte 0x${byte.toString(16)}`);
	}
	const origin = (byte & FLAG_ORIGIN) !== 0 ? r.varint() : undefined;
	const trace = (byte & FLAG_TRACE) !== 0 ? (r.json() as TraceCarrier) : undefined;
	const message = codec.decode(r, hasOld);
	r.expectEnd();
	const frame: ChordFrame = {
		...(origin === undefined ? {} : { origin }),
		...(trace === undefined ? {} : { trace }),
		message,
	};
	validateFrame(frame);
	return frame;
}
