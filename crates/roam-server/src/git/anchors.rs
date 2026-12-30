use super::parser::hash_line_content;
use super::types::{AnchorSide, AnchorStatus, CommentAnchor, ConversationDelivery, GitReviewError, ReviewComment};
use std::collections::{BTreeMap, HashMap};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub fn remap_anchor(anchor: &CommentAnchor, current_file_lines: Option<&[String]>) -> CommentAnchor {
    let mut updated = anchor.clone();
    let Some(lines) = current_file_lines else {
        updated.status = AnchorStatus::Outdated;
        updated.remapped_line = None;
        return updated;
    };

    if anchor.line == 0 {
        updated.status = AnchorStatus::Outdated;
        updated.remapped_line = None;
        return updated;
    }

    let target_idx = usize::try_from(anchor.line.saturating_sub(1)).unwrap_or(usize::MAX);
    if let Some(current_line) = lines.get(target_idx)
        && hash_line_content(current_line) == anchor.line_hash
    {
        updated.status = AnchorStatus::Current;
        updated.remapped_line = Some(anchor.line);
        return updated;
    }

    let mut matches: Vec<u32> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if hash_line_content(line) == anchor.line_hash
            && let Ok(line_no) = u32::try_from(idx.saturating_add(1))
        {
            matches.push(line_no);
        }
    }

    if matches.len() == 1 {
        updated.status = AnchorStatus::Current;
        updated.remapped_line = Some(matches[0]);
    } else {
        updated.status = AnchorStatus::Outdated;
        updated.remapped_line = None;
    }
    updated
}

#[derive(Clone, Debug)]
pub struct CreateCommentInput {
    pub repo_id: String,
    pub author_id: String,
    pub file_path: String,
    pub line: u32,
    pub side: AnchorSide,
    pub line_content: String,
    pub revision_id: String,
    pub body: String,
    pub now_ms: u64,
}

#[derive(Clone, Debug)]
pub struct HandoffInput {
    pub repo_id: String,
    pub conversation_id: String,
    pub comment_ids: Vec<String>,
    pub idempotency_key: Option<String>,
    pub now_ms: u64,
}

#[derive(Default)]
struct ReviewStoreInner {
    comments: BTreeMap<String, ReviewComment>,
    deliveries_by_key: HashMap<String, ConversationDelivery>,
    deliveries_by_conversation: BTreeMap<String, Vec<ConversationDelivery>>,
    read_grants: HashMap<String, bool>,
}

pub struct ReviewCommentStore {
    inner: RwLock<ReviewStoreInner>,
    seq: AtomicU64,
}

impl Default for ReviewCommentStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ReviewCommentStore {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(ReviewStoreInner::default()),
            seq: AtomicU64::new(1),
        }
    }

    pub fn set_read_grant(&self, person_id: &str, allowed: bool) -> Result<(), GitReviewError> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| GitReviewError::Internal("review store lock poisoned".to_owned()))?;
        guard.read_grants.insert(person_id.to_owned(), allowed);
        Ok(())
    }

    pub fn has_read_grant(&self, person_id: &str, default_allowed: bool) -> Result<bool, GitReviewError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| GitReviewError::Internal("review store lock poisoned".to_owned()))?;
        Ok(guard.read_grants.get(person_id).copied().unwrap_or(default_allowed))
    }

    pub fn create_comment(&self, input: CreateCommentInput) -> Result<ReviewComment, GitReviewError> {
        if input.file_path.trim().is_empty() {
            return Err(GitReviewError::InvalidRequest("filePath must not be empty".to_owned()));
        }
        if input.body.trim().is_empty() {
            return Err(GitReviewError::InvalidRequest("body must not be empty".to_owned()));
        }
        if input.line == 0 {
            return Err(GitReviewError::InvalidRequest("line must be >= 1".to_owned()));
        }

        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let id = format!("rc-{seq}");
        let comment = ReviewComment {
            id: id.clone(),
            repo_id: input.repo_id,
            author_id: input.author_id,
            body: input.body,
            anchor: CommentAnchor {
                file_path: input.file_path,
                line: input.line,
                side: input.side,
                line_hash: hash_line_content(&input.line_content),
                revision_id: input.revision_id,
                status: AnchorStatus::Current,
                remapped_line: Some(input.line),
            },
            created_at_ms: input.now_ms,
            updated_at_ms: input.now_ms,
            delivered_to_conversation: None,
        };

        let mut guard = self
            .inner
            .write()
            .map_err(|_| GitReviewError::Internal("review store lock poisoned".to_owned()))?;
        guard.comments.insert(id, comment.clone());
        Ok(comment)
    }

    pub fn list_comments(&self, repo_id: &str) -> Result<Vec<ReviewComment>, GitReviewError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| GitReviewError::Internal("review store lock poisoned".to_owned()))?;
        Ok(guard
            .comments
            .values()
            .filter(|c| c.repo_id == repo_id)
            .cloned()
            .collect())
    }

    pub fn list_comments_remapped<F>(
        &self,
        repo_id: &str,
        mut fetch_lines: F,
    ) -> Result<Vec<ReviewComment>, GitReviewError>
    where
        F: FnMut(&str) -> Option<Vec<String>>,
    {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| GitReviewError::Internal("review store lock poisoned".to_owned()))?;
        let mut cache: HashMap<String, Option<Vec<String>>> = HashMap::new();
        let mut out = Vec::new();
        for comment in guard.comments.values_mut().filter(|c| c.repo_id == repo_id) {
            let file_path = comment.anchor.file_path.clone();
            let lines = cache
                .entry(file_path.clone())
                .or_insert_with(|| fetch_lines(&file_path));
            comment.anchor = remap_anchor(&comment.anchor, lines.as_deref());
            out.push(comment.clone());
        }
        Ok(out)
    }

    pub fn handoff_to_conversation(&self, input: HandoffInput) -> Result<ConversationDelivery, GitReviewError> {
        if input.conversation_id.trim().is_empty() {
            return Err(GitReviewError::InvalidRequest(
                "conversationId must not be empty".to_owned(),
            ));
        }
        if input.comment_ids.is_empty() {
            return Err(GitReviewError::InvalidRequest(
                "commentIds must not be empty".to_owned(),
            ));
        }

        let mut sorted_ids = input.comment_ids.clone();
        sorted_ids.sort();
        sorted_ids.dedup();
        let key = input
            .idempotency_key
            .unwrap_or_else(|| format!("{}::{}::{}", input.repo_id, input.conversation_id, sorted_ids.join(",")));

        let mut guard = self
            .inner
            .write()
            .map_err(|_| GitReviewError::Internal("review store lock poisoned".to_owned()))?;

        if let Some(existing) = guard.deliveries_by_key.get(&key) {
            let mut dup = existing.clone();
            dup.duplicate = true;
            return Ok(dup);
        }

        let mut lines = Vec::new();
        for cid in &sorted_ids {
            let Some(comment) = guard.comments.get_mut(cid) else {
                return Err(GitReviewError::NotFound(format!("comment not found: {cid}")));
            };
            if comment.repo_id != input.repo_id {
                return Err(GitReviewError::Forbidden(format!(
                    "comment {cid} belongs to a different repository"
                )));
            }
            let status_tag = match comment.anchor.status {
                AnchorStatus::Current => "current",
                AnchorStatus::Outdated => "outdated",
            };
            let display_line = comment.anchor.remapped_line.unwrap_or(comment.anchor.line);
            lines.push(format!(
                "- {}:{} [{} @ {}]: {}",
                comment.anchor.file_path, display_line, status_tag, comment.anchor.revision_id, comment.body
            ));
            comment.delivered_to_conversation = Some(input.conversation_id.clone());
            comment.updated_at_ms = input.now_ms;
        }

        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let delivery = ConversationDelivery {
            delivery_id: format!("del-{seq}"),
            conversation_id: input.conversation_id.clone(),
            comment_ids: sorted_ids,
            idempotency_key: key.clone(),
            payload: format!("Git review feedback:\n{}", lines.join("\n")),
            delivered_at_ms: input.now_ms,
            duplicate: false,
        };

        guard.deliveries_by_key.insert(key, delivery.clone());
        guard
            .deliveries_by_conversation
            .entry(input.conversation_id)
            .or_default()
            .push(delivery.clone());
        Ok(delivery)
    }

    pub fn list_deliveries(&self, conversation_id: &str) -> Result<Vec<ConversationDelivery>, GitReviewError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| GitReviewError::Internal("review store lock poisoned".to_owned()))?;
        Ok(guard
            .deliveries_by_conversation
            .get(conversation_id)
            .cloned()
            .unwrap_or_default())
    }
}
