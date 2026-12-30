import { type CSSProperties, type ReactNode } from "react";
import { type SafeMdNode } from "./sanitizer.ts";

const PREVIEW_STYLE: CSSProperties = {
	minHeight: "220px",
	padding: "0.6rem",
	borderRadius: "6px",
	border: "1px solid var(--roam-border, #333)",
	overflowWrap: "anywhere",
};

type NodeRendererMap = {
	readonly [K in SafeMdNode["kind"]]: (node: Extract<SafeMdNode, { readonly kind: K }>, key: string) => ReactNode;
};

function renderChildren(children: readonly SafeMdNode[], prefix: string): ReactNode[] {
	return children.map((child, idx) => renderSafeNode(child, `${prefix}-${idx}`));
}

function renderHeading(depth: 1 | 2 | 3 | 4 | 5 | 6, children: ReactNode[], key: string): ReactNode {
	const tags = [
		<h1 key={key}>{children}</h1>,
		<h2 key={key}>{children}</h2>,
		<h3 key={key}>{children}</h3>,
		<h4 key={key}>{children}</h4>,
		<h5 key={key}>{children}</h5>,
		<h6 key={key}>{children}</h6>,
	] as const;
	return tags[depth - 1];
}

const NODE_RENDERERS: NodeRendererMap = {
	text: (node) => node.text,
	br: (_node, key) => <br key={key} />,
	hr: (_node, key) => <hr key={key} />,
	codespan: (node, key) => <code key={key}>{node.text}</code>,
	code: (node, key) => (
		<pre key={key}>
			<code>{node.text}</code>
		</pre>
	),
	strong: (node, key) => <strong key={key}>{renderChildren(node.children, key)}</strong>,
	em: (node, key) => <em key={key}>{renderChildren(node.children, key)}</em>,
	del: (node, key) => <del key={key}>{renderChildren(node.children, key)}</del>,
	link: (node, key) => (
		<a key={key} href={node.href} title={node.title || undefined} rel="noopener noreferrer" target="_blank">
			{renderChildren(node.children, key)}
		</a>
	),
	paragraph: (node, key) => <p key={key}>{renderChildren(node.children, key)}</p>,
	blockquote: (node, key) => <blockquote key={key}>{renderChildren(node.children, key)}</blockquote>,
	list: (node, key) => {
		const items = node.items.map((item, idx) => <li key={`${key}-li-${idx}`}>{renderChildren(item, `${key}-li-${idx}`)}</li>);
		return node.ordered ? <ol key={key}>{items}</ol> : <ul key={key}>{items}</ul>;
	},
	heading: (node, key) => renderHeading(node.depth, renderChildren(node.children, key), key),
};

function renderSafeNode(node: SafeMdNode, key: string): ReactNode {
	const renderer = NODE_RENDERERS[node.kind] as (n: SafeMdNode, k: string) => ReactNode;
	return renderer(node, key);
}

export function MarkdownPreview(props: { readonly nodes: readonly SafeMdNode[] }): ReactNode {
	return (
		<div>
			<h2>Sanitized Preview</h2>
			<div style={PREVIEW_STYLE} data-testid="markdown-preview">
				{props.nodes.map((node, idx) => renderSafeNode(node, `md-${idx}`))}
			</div>
		</div>
	);
}
