import { PRESENCE_MAX, PRESENCE_MS, type PresentPerson } from "./types.ts";

export class PresenceThrottle {
	private readonly intervalMs: number;
	private readonly onFlush: (json: string) => void;
	private readonly now: () => number;
	private lastSentAt = 0;
	private pendingJson: string | undefined;
	private timer: ReturnType<typeof setTimeout> | undefined;

	constructor(onFlush: (json: string) => void, intervalMs = PRESENCE_MS, now = () => Date.now()) {
		this.onFlush = onFlush;
		this.intervalMs = intervalMs;
		this.now = now;
	}

	submit(value: unknown): void {
		const json = JSON.stringify(value === undefined ? null : value);
		if (json.length > PRESENCE_MAX) {
			throw new Error(`presence payload exceeds ${PRESENCE_MAX} bytes`);
		}
		this.pendingJson = json;
		if (this.timer !== undefined) return;
		const elapsed = this.now() - this.lastSentAt;
		const wait = this.lastSentAt === 0 || elapsed >= this.intervalMs ? 0 : this.intervalMs - elapsed;
		if (wait === 0) {
			this.flush();
		} else {
			this.timer = setTimeout(() => this.flush(), wait);
		}
	}

	flush(): void {
		if (this.timer !== undefined) {
			clearTimeout(this.timer);
			this.timer = undefined;
		}
		if (this.pendingJson === undefined) return;
		const payload = this.pendingJson;
		this.pendingJson = undefined;
		this.lastSentAt = this.now();
		this.onFlush(payload);
	}

	dispose(): void {
		if (this.timer !== undefined) {
			clearTimeout(this.timer);
			this.timer = undefined;
		}
		this.pendingJson = undefined;
	}
}

export function tagPresenceMe(
	people: readonly Omit<PresentPerson, "me">[],
	myFrameId: string,
): readonly PresentPerson[] {
	return people.map((p) => ({ ...p, me: p.frame === myFrameId }));
}
