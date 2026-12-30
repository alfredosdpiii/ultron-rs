import type { RegisterFixture } from "./register.ts";

export interface RenderedSnapshot {
	readonly revision: number;
	readonly html: string;
	readonly state: Readonly<Record<string, unknown>>;
}

export interface ComponentFixture {
	readonly renders: readonly RenderedSnapshot[];
	readonly latest: RenderedSnapshot;
	triggerAction(name: string, payload: unknown): Promise<RenderedSnapshot>;
	invokeOffer(name: string, payload: unknown): Promise<{ readonly result: unknown; readonly revision: number }>;
}

export function createComponentFixture(
	registerFixture: RegisterFixture,
	render: (state: Readonly<Record<string, unknown>>, revision: number) => string,
): ComponentFixture {
	const renders: RenderedSnapshot[] = [];

	function snapshot(): RenderedSnapshot {
		const obj: Record<string, unknown> = {};
		for (const [k, v] of registerFixture.state.entries()) {
			obj[k] = v;
		}
		const snap: RenderedSnapshot = {
			revision: registerFixture.revision,
			html: render(obj, registerFixture.revision),
			state: obj,
		};
		renders.push(snap);
		return snap;
	}

	snapshot();

	return {
		renders,
		get latest() {
			return renders[renders.length - 1]!;
		},
		async triggerAction(name, payload) {
			await registerFixture.invokeAction(name, payload);
			return snapshot();
		},
		async invokeOffer(name, payload) {
			return registerFixture.invokeOffer(name, payload);
		},
	};
}
