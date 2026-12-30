use super::query::{
    ParsedQuery, compute_branch_lineage, derive_authorized_suggestions, entry_on_lineage, extract_snippet, parse_query,
};
use super::store::{from_db_u64, load_branches, map_sql, to_db_i64};
use super::types::{
    ConversationSource, DEFAULT_SEARCH_LIMIT, DEFAULT_SNIPPET_CHARS, IndexableEntry, MAX_SEARCH_LIMIT,
    SEARCH_INDEX_SCHEMA_VERSION, SearchCursor, SearchHit, SearchIndexError, SearchPage, SearchQuery, format_entry_ref,
};
use rusqlite::{Connection, types::Value as SqlValue};
use std::collections::BTreeMap;

pub(super) fn empty_page(stale: bool) -> SearchPage {
    SearchPage {
        hits: Vec::new(),
        total_hits: 0,
        has_more: false,
        next_cursor: None,
        suggestions: Vec::new(),
        stale,
        schema_version: SEARCH_INDEX_SCHEMA_VERSION,
    }
}

pub(super) fn normalize_limit(raw: usize) -> usize {
    if raw == 0 {
        DEFAULT_SEARCH_LIMIT
    } else {
        raw.min(MAX_SEARCH_LIMIT)
    }
}

fn append_common_filters(
    where_clauses: &mut Vec<String>,
    sql_params: &mut Vec<SqlValue>,
    query: &SearchQuery,
    use_active_lineage_col: bool,
) {
    if use_active_lineage_col && !query.include_orphaned_branches {
        where_clauses.push("e.on_active_lineage = 1".to_owned());
    }
    if let Some(before_seq) = query.before_seq {
        sql_params.push(SqlValue::Integer(to_db_i64(before_seq)));
        where_clauses.push(format!("e.seq < ?{}", sql_params.len()));
    }
    if let Some(sessions) = &query.session_filter {
        let placeholders: Vec<String> = sessions
            .iter()
            .map(|sid| {
                sql_params.push(SqlValue::Text(sid.clone()));
                format!("?{}", sql_params.len())
            })
            .collect();
        where_clauses.push(format!("e.session_id IN ({})", placeholders.join(", ")));
    }
}

fn append_cursor_filter(where_clauses: &mut Vec<String>, sql_params: &mut Vec<SqlValue>, cursor: &SearchCursor) {
    sql_params.push(SqlValue::Integer(to_db_i64(cursor.created_at_ms)));
    let p_ts = sql_params.len();
    sql_params.push(SqlValue::Text(cursor.session_id.clone()));
    let p_sid = sql_params.len();
    sql_params.push(SqlValue::Integer(to_db_i64(cursor.seq)));
    let p_seq = sql_params.len();
    where_clauses.push(format!(
        "(e.created_at_ms < ?{p_ts} OR (e.created_at_ms = ?{p_ts} AND (e.session_id > ?{p_sid} OR (e.session_id = ?{p_sid} AND e.seq < ?{p_seq}))))"
    ));
}

pub(super) fn execute_fast_fts_search(
    conn: &Connection,
    parsed: &ParsedQuery,
    query: &SearchQuery,
    cursor: Option<&SearchCursor>,
    limit: usize,
) -> Result<SearchPage, SearchIndexError> {
    let Some(fts_expr) = parsed.to_fts_match() else {
        return Ok(empty_page(false));
    };

    let mut count_where = vec!["search_entries_fts MATCH ?1".to_owned()];
    let mut count_params: Vec<SqlValue> = vec![SqlValue::Text(fts_expr)];
    append_common_filters(&mut count_where, &mut count_params, query, true);

    let count_sql = format!(
        "SELECT COUNT(*)
         FROM search_entries_fts
         JOIN search_entries e ON e.rowid = search_entries_fts.rowid
         WHERE {}",
        count_where.join(" AND ")
    );
    let total_hits = from_db_u64(
        conn.query_row(&count_sql, rusqlite::params_from_iter(count_params.iter()), |r| {
            r.get::<_, i64>(0)
        })
        .map_err(|err| map_sql("count fts hits", err))?,
    );

    let mut page_where = count_where;
    let mut page_params = count_params;
    if let Some(c) = cursor {
        append_cursor_filter(&mut page_where, &mut page_params, c);
    }
    page_params.push(SqlValue::Integer(to_db_i64((limit + 1) as u64)));
    let limit_idx = page_params.len();

    let page_sql = format!(
        "SELECT e.session_id, e.seq, e.entry_id, e.branch_id, e.role, e.author_id, e.content, e.created_at_ms
         FROM search_entries_fts
         JOIN search_entries e ON e.rowid = search_entries_fts.rowid
         WHERE {}
         ORDER BY e.created_at_ms DESC, e.session_id ASC, e.seq DESC
         LIMIT ?{limit_idx}",
        page_where.join(" AND ")
    );

    let mut stmt = conn
        .prepare(&page_sql)
        .map_err(|err| map_sql("prepare fts page query", err))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(page_params.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                from_db_u64(r.get(1)?),
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                from_db_u64(r.get(7)?),
            ))
        })
        .map_err(|err| map_sql("execute fts page query", err))?;

    let mut raw_hits = Vec::new();
    for row in rows {
        raw_hits.push(row.map_err(|err| map_sql("decode fts hit", err))?);
    }

    let has_more = raw_hits.len() > limit;
    if has_more {
        raw_hits.truncate(limit);
    }

    let content_refs: Vec<&str> = raw_hits.iter().map(|r| r.6.as_str()).collect();
    let suggestions = if !content_refs.is_empty() {
        derive_authorized_suggestions(&content_refs, parsed, 5)
    } else {
        authorized_fallback_suggestions(conn, query, parsed)?
    };

    let hits: Vec<SearchHit> = raw_hits
        .into_iter()
        .map(
            |(session_id, seq, entry_id, branch_id, role, author_id, content, created_at_ms)| {
                let entry_ref = format_entry_ref(&session_id, &entry_id);
                let snippet = extract_snippet(&content, parsed, DEFAULT_SNIPPET_CHARS);
                SearchHit {
                    session_id,
                    seq,
                    entry_id,
                    entry_ref,
                    branch_id,
                    role,
                    author_id,
                    snippet,
                    created_at_ms,
                }
            },
        )
        .collect();

    let next_cursor = if has_more {
        hits.last().map(|h| {
            SearchCursor {
                created_at_ms: h.created_at_ms,
                session_id: h.session_id.clone(),
                seq: h.seq,
            }
            .encode()
        })
    } else {
        None
    };

    Ok(SearchPage {
        hits,
        total_hits,
        has_more,
        next_cursor,
        suggestions,
        stale: false,
        schema_version: SEARCH_INDEX_SCHEMA_VERSION,
    })
}

pub(super) fn execute_verified_search(
    conn: &Connection,
    parsed: &ParsedQuery,
    query: &SearchQuery,
    cursor: Option<&SearchCursor>,
    limit: usize,
) -> Result<SearchPage, SearchIndexError> {
    let mut where_clauses: Vec<String> = Vec::new();
    let mut sql_params: Vec<SqlValue> = Vec::new();
    let from_clause = if let Some(fts_expr) = parsed.to_fts_match() {
        sql_params.push(SqlValue::Text(fts_expr));
        where_clauses.push(format!("search_entries_fts MATCH ?{}", sql_params.len()));
        "search_entries_fts JOIN search_entries e ON e.rowid = search_entries_fts.rowid"
    } else {
        "search_entries e"
    };

    append_common_filters(&mut where_clauses, &mut sql_params, query, query.branch_id.is_none());
    let where_sql = if where_clauses.is_empty() {
        "1 = 1".to_owned()
    } else {
        where_clauses.join(" AND ")
    };

    let sql = format!(
        "SELECT e.session_id, e.seq, e.entry_id, e.branch_id, e.role, e.author_id, e.content, e.content_lower, e.created_at_ms
         FROM {from_clause}
         WHERE {where_sql}
         ORDER BY e.created_at_ms DESC, e.session_id ASC, e.seq DESC"
    );

    let mut branch_lineages: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sql("prepare verified search", err))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(sql_params.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                from_db_u64(r.get(1)?),
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                from_db_u64(r.get(8)?),
            ))
        })
        .map_err(|err| map_sql("query verified search", err))?;

    let mut total_hits = 0u64;
    let mut page_rows = Vec::new();
    for row in rows {
        let (session_id, seq, entry_id, branch_id, role, author_id, content, content_lower, created_at_ms) =
            row.map_err(|err| map_sql("decode verified row", err))?;
        if let Some(target_branch) = query.branch_id.as_deref()
            && !query.include_orphaned_branches
        {
            let lineage = if let Some(cached) = branch_lineages.get(&session_id) {
                cached
            } else {
                let branches = load_branches(conn, &session_id)?;
                let computed = compute_branch_lineage(&branches, target_branch);
                branch_lineages.insert(session_id.clone(), computed);
                match branch_lineages.get(&session_id) {
                    Some(l) => l,
                    None => continue,
                }
            };
            let entry_stub = IndexableEntry {
                session_id: session_id.clone(),
                seq,
                entry_id: entry_id.clone(),
                branch_id: branch_id.clone(),
                role: role.clone(),
                author_id: author_id.clone(),
                content: String::new(),
                created_at_ms,
            };
            if !entry_on_lineage(&entry_stub, lineage) {
                continue;
            }
        }
        if !parsed.matches_text(&content_lower) {
            continue;
        }
        total_hits += 1;
        if let Some(c) = cursor
            && !after_cursor(created_at_ms, &session_id, seq, c)
        {
            continue;
        }
        if page_rows.len() <= limit {
            page_rows.push((
                session_id,
                seq,
                entry_id,
                branch_id,
                role,
                author_id,
                content,
                created_at_ms,
            ));
        }
    }

    let has_more = page_rows.len() > limit;
    if has_more {
        page_rows.truncate(limit);
    }

    let content_refs: Vec<&str> = page_rows.iter().map(|r| r.6.as_str()).collect();
    let suggestions = if !content_refs.is_empty() {
        derive_authorized_suggestions(&content_refs, parsed, 5)
    } else {
        authorized_fallback_suggestions(conn, query, parsed)?
    };

    let hits: Vec<SearchHit> = page_rows
        .into_iter()
        .map(
            |(session_id, seq, entry_id, branch_id, role, author_id, content, created_at_ms)| {
                let entry_ref = format_entry_ref(&session_id, &entry_id);
                let snippet = extract_snippet(&content, parsed, DEFAULT_SNIPPET_CHARS);
                SearchHit {
                    session_id,
                    seq,
                    entry_id,
                    entry_ref,
                    branch_id,
                    role,
                    author_id,
                    snippet,
                    created_at_ms,
                }
            },
        )
        .collect();

    let next_cursor = if has_more {
        hits.last().map(|h| {
            SearchCursor {
                created_at_ms: h.created_at_ms,
                session_id: h.session_id.clone(),
                seq: h.seq,
            }
            .encode()
        })
    } else {
        None
    };

    Ok(SearchPage {
        hits,
        total_hits,
        has_more,
        next_cursor,
        suggestions,
        stale: false,
        schema_version: SEARCH_INDEX_SCHEMA_VERSION,
    })
}

fn authorized_fallback_suggestions(
    conn: &Connection,
    query: &SearchQuery,
    parsed: &ParsedQuery,
) -> Result<Vec<String>, SearchIndexError> {
    let mut where_clauses: Vec<String> = Vec::new();
    let mut sql_params: Vec<SqlValue> = Vec::new();
    append_common_filters(&mut where_clauses, &mut sql_params, query, true);
    let where_sql = if where_clauses.is_empty() {
        "1 = 1".to_owned()
    } else {
        where_clauses.join(" AND ")
    };
    let sql = format!(
        "SELECT e.content FROM search_entries e WHERE {where_sql}
         ORDER BY e.created_at_ms DESC, e.session_id ASC, e.seq DESC
         LIMIT 64"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sql("prepare fallback suggestions", err))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(sql_params.iter()), |r| r.get::<_, String>(0))
        .map_err(|err| map_sql("query fallback suggestions", err))?;
    let mut contents = Vec::new();
    for row in rows {
        contents.push(row.map_err(|err| map_sql("decode fallback suggestion row", err))?);
    }
    let refs: Vec<&str> = contents.iter().map(String::as_str).collect();
    Ok(derive_authorized_suggestions(&refs, parsed, 5))
}

fn after_cursor(created_at_ms: u64, session_id: &str, seq: u64, c: &SearchCursor) -> bool {
    created_at_ms < c.created_at_ms
        || (created_at_ms == c.created_at_ms
            && (session_id > c.session_id.as_str() || (session_id == c.session_id.as_str() && seq < c.seq)))
}

/// Reference full-scan implementation over `ConversationSource` snapshots used for parity
/// verification against `SearchIndexStore::search`.
pub fn full_scan_search(sources: &[ConversationSource], query: &SearchQuery) -> Result<SearchPage, SearchIndexError> {
    let parsed = parse_query(&query.query)?;
    let limit = normalize_limit(query.limit);
    let cursor = match query.cursor.as_deref() {
        Some(c) if !c.is_empty() => Some(SearchCursor::decode(c)?),
        _ => None,
    };
    if let Some(filter) = &query.session_filter
        && filter.is_empty()
    {
        return Ok(empty_page(false));
    }

    let mut authorized_visible: Vec<&IndexableEntry> = Vec::new();
    let mut matched: Vec<&IndexableEntry> = Vec::new();

    for conv in sources {
        if conv.deleted {
            continue;
        }
        if let Some(filter) = &query.session_filter
            && !filter.contains(&conv.session_id)
        {
            continue;
        }
        let target_branch = query.branch_id.as_deref().unwrap_or(&conv.active_branch_id);
        let lineage = compute_branch_lineage(&conv.branches, target_branch);
        for entry in &conv.entries {
            if !query.include_orphaned_branches && !entry_on_lineage(entry, &lineage) {
                continue;
            }
            if let Some(before) = query.before_seq
                && entry.seq >= before
            {
                continue;
            }
            authorized_visible.push(entry);
            let lower = entry.content.to_lowercase();
            if parsed.matches_text(&lower) {
                matched.push(entry);
            }
        }
    }

    let cmp = |a: &&IndexableEntry, b: &&IndexableEntry| {
        b.created_at_ms
            .cmp(&a.created_at_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
            .then_with(|| b.seq.cmp(&a.seq))
    };
    matched.sort_by(cmp);
    let total_hits = matched.len() as u64;

    let mut page_entries: Vec<&IndexableEntry> = matched
        .into_iter()
        .filter(|e| {
            cursor
                .as_ref()
                .is_none_or(|c| after_cursor(e.created_at_ms, &e.session_id, e.seq, c))
        })
        .take(limit + 1)
        .collect();

    let has_more = page_entries.len() > limit;
    if has_more {
        page_entries.truncate(limit);
    }

    let suggestions = if !page_entries.is_empty() {
        let refs: Vec<&str> = page_entries.iter().map(|e| e.content.as_str()).collect();
        derive_authorized_suggestions(&refs, &parsed, 5)
    } else {
        authorized_visible.sort_by(cmp);
        let refs: Vec<&str> = authorized_visible.iter().take(64).map(|e| e.content.as_str()).collect();
        derive_authorized_suggestions(&refs, &parsed, 5)
    };

    let hits: Vec<SearchHit> = page_entries
        .into_iter()
        .map(|e| SearchHit {
            session_id: e.session_id.clone(),
            seq: e.seq,
            entry_id: e.entry_id.clone(),
            entry_ref: format_entry_ref(&e.session_id, &e.entry_id),
            branch_id: e.branch_id.clone(),
            role: e.role.clone(),
            author_id: e.author_id.clone(),
            snippet: extract_snippet(&e.content, &parsed, DEFAULT_SNIPPET_CHARS),
            created_at_ms: e.created_at_ms,
        })
        .collect();

    let next_cursor = if has_more {
        hits.last().map(|h| {
            SearchCursor {
                created_at_ms: h.created_at_ms,
                session_id: h.session_id.clone(),
                seq: h.seq,
            }
            .encode()
        })
    } else {
        None
    };

    Ok(SearchPage {
        hits,
        total_hits,
        has_more,
        next_cursor,
        suggestions,
        stale: false,
        schema_version: SEARCH_INDEX_SCHEMA_VERSION,
    })
}
