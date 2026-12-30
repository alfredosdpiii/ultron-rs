declare module "node:fs" {
	export function readFileSync(path: string | URL, encoding: "utf8"): string;
}

declare module "node:zlib" {
	export function deflateRawSync(buf: Uint8Array, options?: { readonly level?: number }): Uint8Array;
	export function inflateRawSync(buf: Uint8Array, options?: { readonly maxOutputLength?: number }): Uint8Array;
}
