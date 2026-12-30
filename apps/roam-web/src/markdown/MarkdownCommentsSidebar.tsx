import { Button } from "@base-ui/react/button";
import { type CSSProperties, type ReactNode } from "react";
import type { AgentHandoffMessage, InlineComment } from "./model.ts";

const CARD_STYLE: CSSProperties = {
	padding: "0.6rem",
	borderRadius: "6px",
	border: "1px solid var(--roam-border, #333)",
	marginTop: "0.5rem",
};

const ROW_STYLE: CSSProperties = {
	display: "flex",
	flexWrap: "wrap",
	gap: "0.4rem",
	alignItems: "center",
	justifyContent: "space-between",
};

const PILL_STYLE: CSSProperties = {
	padding: "0.15rem 0.5rem",
	borderRadius: "999px",
	fontSize: "0.8rem",
	border: "1px solid var(--roam-border, #444)",
};

function CommentCard(props: {
	readonly comment: InlineComment;
	readonly onHandoff: (commentId: string) => void;
}): ReactNode {
	return (
		<div style={CARD_STYLE} data-testid={`comment-item-${props.comment.id}`} data-comment-status={props.comment.status}>
			<div style={ROW_STYLE}>
				<strong>{props.comment.author}</strong>
				<span style={PILL_STYLE} data-testid={`comment-status-${props.comment.id}`}>
					{props.comment.status === "stale" ? `Stale (${props.comment.staleReason ?? "drifted"})` : "Active"}
				</span>
			</div>
			<p data-testid={`comment-quote-${props.comment.id}`}>
				Quote: <code>{props.comment.currentQuote || props.comment.originalQuote}</code>
			</p>
			<p>{props.comment.body}</p>
			<Button className="roam-btn" data-testid={`handoff-comment-${props.comment.id}`} onClick={() => props.onHandoff(props.comment.id)}>
				{props.comment.handoffMessageId ? "Sent to Agent" : "Send to Agent"}
			</Button>
		</div>
	);
}

export function MarkdownCommentsSidebar(props: {
	readonly comments: readonly InlineComment[];
	readonly handoffMessages: readonly AgentHandoffMessage[];
	readonly commentBody: string;
	readonly onCommentBodyChange: (next: string) => void;
	readonly onAddComment: () => void;
	readonly onHandoff: (commentId: string) => void;
}): ReactNode {
	return (
		<div style={CARD_STYLE} data-testid="markdown-comments-sidebar">
			<h2>Inline Comments ({props.comments.length})</h2>
			<div style={ROW_STYLE}>
				<input
					type="text"
					data-testid="comment-input"
					placeholder="Comment on selected text..."
					value={props.commentBody}
					onChange={(e) => props.onCommentBodyChange(e.target.value)}
				/>
				<Button className="roam-btn" data-testid="add-comment-btn" onClick={props.onAddComment}>
					Add Comment
				</Button>
			</div>
			{props.comments.map((comment) => (
				<CommentCard key={comment.id} comment={comment} onHandoff={props.onHandoff} />
			))}
			<div data-testid="markdown-handoff-list" data-handoff-count={props.handoffMessages.length}>
				<h3>Agent Handoff Messages ({props.handoffMessages.length})</h3>
				{props.handoffMessages.map((msg) => (
					<pre key={msg.messageId} data-testid={`handoff-msg-${msg.commentId}`}>
						{msg.xmlPayload}
					</pre>
				))}
			</div>
		</div>
	);
}
