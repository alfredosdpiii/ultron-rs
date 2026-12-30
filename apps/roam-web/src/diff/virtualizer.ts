export interface DiffVirtualWindowInput {
	readonly totalRows: number;
	readonly scrollTop: number;
	readonly viewportHeight: number;
	readonly rowHeight: number;
	readonly overscan?: number;
}

export interface DiffVirtualWindow {
	readonly startIndex: number;
	readonly endIndex: number;
	readonly offsetTopPx: number;
	readonly totalHeightPx: number;
	readonly visibleCount: number;
}

export function computeDiffWindow(input: DiffVirtualWindowInput): DiffVirtualWindow {
	const total = Math.max(0, Math.floor(input.totalRows));
	const rowH = Math.max(1, input.rowHeight);
	if (total === 0) {
		return { startIndex: 0, endIndex: 0, offsetTopPx: 0, totalHeightPx: 0, visibleCount: 0 };
	}
	const viewH = Math.max(rowH, input.viewportHeight);
	const over = Math.max(0, input.overscan ?? 8);
	const first = Math.floor(Math.max(0, Math.min(input.scrollTop, Math.max(0, total * rowH - viewH))) / rowH);
	const startIndex = Math.max(0, first - over);
	const endIndex = Math.min(total, first + Math.ceil(viewH / rowH) + over);
	return {
		startIndex,
		endIndex,
		offsetTopPx: startIndex * rowH,
		totalHeightPx: total * rowH,
		visibleCount: endIndex - startIndex,
	};
}
