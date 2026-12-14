use std::ops::Bound;

use chrono::{NaiveDate, TimeZone, Utc};
use tantivy::collector::TopDocs;
use tantivy::query::{
    BooleanQuery, BoostQuery, FuzzyTermQuery, Occur, PhraseQuery, Query, RangeQuery, TermQuery,
};
use tantivy::schema::{Field, IndexRecordOption, Value};
use tantivy::snippet::SnippetGenerator;
use tantivy::{TantivyDocument, Term};

use crate::db::queries::{hydrate_search_results, LiveSearchFilters};
use crate::db::Database;
use crate::error::AppResult;
use crate::models::{MessageListPage, SearchQueryRequest};
use crate::search::SearchEngine;

#[derive(Debug, Default)]
pub struct ParsedSearchQuery {
    pub free_terms: Vec<String>,
    pub exact_phrases: Vec<String>,
    pub from_terms: Vec<String>,
    pub to_terms: Vec<String>,
    pub subject_terms: Vec<String>,
    pub before_ts: Option<i64>,
    pub after_ts: Option<i64>,
    pub is_read: Option<bool>,
    pub is_starred: Option<bool>,
    pub has_attachments: Option<bool>,
}

impl ParsedSearchQuery {
    pub fn has_tantivy_clauses(&self) -> bool {
        !self.free_terms.is_empty()
            || !self.exact_phrases.is_empty()
            || !self.from_terms.is_empty()
            || !self.to_terms.is_empty()
            || !self.subject_terms.is_empty()
    }
}

/// Tokenizes a Gmail-style search query supporting:
/// `from:`, `to:`, `subject:`, `has:attachment`, `before:YYYY-MM-DD`, `after:YYYY-MM-DD`,
/// `is:unread`, `is:read`, `is:starred`, `"exact phrase"`, and free-text fuzzy terms.
pub fn parse_gmail_query(input: &str) -> ParsedSearchQuery {
    let mut parsed = ParsedSearchQuery::default();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }

        // Quoted exact phrase
        if chars[i] == '"' {
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            let phrase: String = chars[start..i].iter().collect();
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            let trimmed = phrase.trim();
            if !trimmed.is_empty() {
                parsed.exact_phrases.push(trimmed.to_string());
            }
            continue;
        }

        // Read token (may contain quoted value after operator like subject:"Q4 Review")
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            if chars[i] == '"' {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    i += 1;
                }
                if i < chars.len() {
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
        let token: String = chars[start..i].iter().collect();

        if let Some((op, raw_val)) = token.split_once(':') {
            let val = raw_val.trim_matches('"').trim();
            if val.is_empty() {
                continue;
            }
            match op.to_lowercase().as_str() {
                "from" => parsed.from_terms.push(val.to_string()),
                "to" => parsed.to_terms.push(val.to_string()),
                "subject" => parsed.subject_terms.push(val.to_string()),
                "has" if val.eq_ignore_ascii_case("attachment")
                    || val.eq_ignore_ascii_case("attachments") =>
                {
                    parsed.has_attachments = Some(true);
                }
                "is" => match val.to_lowercase().as_str() {
                    "unread" => parsed.is_read = Some(false),
                    "read" => parsed.is_read = Some(true),
                    "starred" => parsed.is_starred = Some(true),
                    _ => {}
                },
                "before" => {
                    if let Some(ts) = parse_date_end_of_day(val) {
                        parsed.before_ts = Some(ts);
                    }
                }
                "after" => {
                    if let Some(ts) = parse_date_start_of_day(val) {
                        parsed.after_ts = Some(ts);
                    }
                }
                _ => {
                    parsed.free_terms.push(token);
                }
            }
        } else {
            parsed.free_terms.push(token);
        }
    }

    parsed
}

fn parse_date_start_of_day(s: &str) -> Option<i64> {
    let normalized = s.replace('/', "-");
    let date = NaiveDate::parse_from_str(&normalized, "%Y-%m-%d").ok()?;
    let dt = date.and_hms_opt(0, 0, 0)?;
    Some(Utc.from_utc_datetime(&dt).timestamp())
}

fn parse_date_end_of_day(s: &str) -> Option<i64> {
    let normalized = s.replace('/', "-");
    let date = NaiveDate::parse_from_str(&normalized, "%Y-%m-%d").ok()?;
    let dt = date.and_hms_opt(23, 59, 59)?;
    Some(Utc.from_utc_datetime(&dt).timestamp())
}

fn tokenize_text(index: &tantivy::Index, text: &str) -> Vec<String> {
    let mut analyzer = index
        .tokenizers()
        .get("default")
        .expect("default tokenizer must exist");
    let mut stream = analyzer.token_stream(text);
    let mut tokens = Vec::new();
    while stream.advance() {
        tokens.push(stream.token().text.clone());
    }
    tokens
}

fn fuzzy_distance_for_term(term: &str) -> u8 {
    let len = term.chars().count();
    if len >= 8 {
        2
    } else if len >= 4 {
        1
    } else {
        0
    }
}

fn build_field_term_query(field: Field, token: &str, boost: f32) -> Box<dyn Query> {
    let term = Term::from_field_text(field, token);
    let dist = fuzzy_distance_for_term(token);
    if dist == 0 {
        let q: Box<dyn Query> = Box::new(TermQuery::new(term, IndexRecordOption::WithFreqs));
        Box::new(BoostQuery::new(q, boost))
    } else {
        // Combine exact match (higher boost) + fuzzy match so exact hits rank above typos
        let exact: Box<dyn Query> = Box::new(BoostQuery::new(
            Box::new(TermQuery::new(term.clone(), IndexRecordOption::WithFreqs)),
            boost * 2.0,
        ));
        let fuzzy: Box<dyn Query> = Box::new(BoostQuery::new(
            Box::new(FuzzyTermQuery::new(term, dist, true)),
            boost,
        ));
        Box::new(BooleanQuery::new(vec![
            (Occur::Should, exact),
            (Occur::Should, fuzzy),
        ]))
    }
}

fn build_phrase_or_term_query(
    index: &tantivy::Index,
    fields: &[Field],
    phrase: &str,
) -> Option<Box<dyn Query>> {
    let tokens = tokenize_text(index, phrase);
    if tokens.is_empty() {
        return None;
    }

    let mut per_field: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for &field in fields {
        if tokens.len() == 1 {
            let term = Term::from_field_text(field, &tokens[0]);
            per_field.push((
                Occur::Should,
                Box::new(TermQuery::new(term, IndexRecordOption::WithFreqs)),
            ));
        } else {
            let terms: Vec<Term> = tokens
                .iter()
                .map(|t| Term::from_field_text(field, t))
                .collect();
            per_field.push((Occur::Should, Box::new(PhraseQuery::new(terms))));
        }
    }

    Some(Box::new(BooleanQuery::new(per_field)))
}

/// Executes the two-step search:
/// 1. Tantivy resolves immutable text/operator/date clauses -> returns `(message_id, snippet)`
/// 2. SQLite hydrates live rows and applies mutable filters (`is:unread`, `has:attachment`, folder)
pub fn execute_search(
    db: &Database,
    search: &SearchEngine,
    req: &SearchQueryRequest,
) -> AppResult<MessageListPage> {
    let parsed = parse_gmail_query(&req.query);

    let live_filters = LiveSearchFilters {
        account_id: req.account_id,
        folder_id: req.folder_id,
        is_read: parsed.is_read,
        is_starred: parsed.is_starred,
        has_attachments: parsed.has_attachments,
        before_ts: parsed.before_ts,
        after_ts: parsed.after_ts,
    };

    let conn = db.conn()?;

    if !parsed.has_tantivy_clauses() {
        return hydrate_search_results(
            &conn,
            None,
            &live_filters,
            &req.sort,
            req.threaded,
            req.limit,
        );
    }

    let fields = search.fields;
    let mut must_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();

    if let Some(aid) = req.account_id {
        let term = Term::from_field_u64(fields.account_id, aid as u64);
        must_clauses.push((
            Occur::Must,
            Box::new(TermQuery::new(term, IndexRecordOption::Basic)),
        ));
    }

    if parsed.before_ts.is_some() || parsed.after_ts.is_some() {
        let lower = parsed
            .after_ts
            .map(Bound::Included)
            .unwrap_or(Bound::Unbounded);
        let upper = parsed
            .before_ts
            .map(Bound::Included)
            .unwrap_or(Bound::Unbounded);
        must_clauses.push((
            Occur::Must,
            Box::new(RangeQuery::new_i64_bounds("date".to_string(), lower, upper)),
        ));
    }

    for phrase in &parsed.exact_phrases {
        if let Some(q) = build_phrase_or_term_query(
            &search.index,
            &[fields.subject, fields.body, fields.from, fields.to],
            phrase,
        ) {
            must_clauses.push((Occur::Must, q));
        }
    }

    for val in &parsed.from_terms {
        for tok in tokenize_text(&search.index, val) {
            must_clauses.push((Occur::Must, build_field_term_query(fields.from, &tok, 1.5)));
        }
    }

    for val in &parsed.to_terms {
        for tok in tokenize_text(&search.index, val) {
            must_clauses.push((Occur::Must, build_field_term_query(fields.to, &tok, 1.5)));
        }
    }

    for val in &parsed.subject_terms {
        for tok in tokenize_text(&search.index, val) {
            must_clauses.push((
                Occur::Must,
                build_field_term_query(fields.subject, &tok, 2.0),
            ));
        }
    }

    for free in &parsed.free_terms {
        for tok in tokenize_text(&search.index, free) {
            let sub = BooleanQuery::new(vec![
                (
                    Occur::Should,
                    build_field_term_query(fields.subject, &tok, 2.5),
                ),
                (
                    Occur::Should,
                    build_field_term_query(fields.from, &tok, 1.8),
                ),
                (
                    Occur::Should,
                    build_field_term_query(fields.to, &tok, 1.2),
                ),
                (
                    Occur::Should,
                    build_field_term_query(fields.body, &tok, 1.0),
                ),
            ]);
            must_clauses.push((Occur::Must, Box::new(sub)));
        }
    }

    if must_clauses.is_empty() {
        return hydrate_search_results(
            &conn,
            None,
            &live_filters,
            &req.sort,
            req.threaded,
            req.limit,
        );
    }

    let final_query = BooleanQuery::new(must_clauses);
    let searcher = search.reader.searcher();
    let target_limit = req.limit.clamp(1, 2000);

    let mut body_snippet_gen = SnippetGenerator::create(&searcher, &final_query, fields.body)?;
    body_snippet_gen.set_max_num_chars(160);
    let mut subject_snippet_gen =
        SnippetGenerator::create(&searcher, &final_query, fields.subject)?;
    subject_snippet_gen.set_max_num_chars(140);

    let highlight_terms: Vec<String> = parsed
        .free_terms
        .iter()
        .chain(parsed.subject_terms.iter())
        .chain(parsed.from_terms.iter())
        .chain(parsed.to_terms.iter())
        .chain(parsed.exact_phrases.iter())
        .flat_map(|s| tokenize_text(&search.index, s))
        .collect();

    // Escalate candidate budget when live SQLite filters prune Tantivy hits so eligible matches
    // are not starved by higher-ranked ineligible (e.g. read or deleted) documents.
    let total_docs = (searcher.num_docs() as usize).max(1);
    let initial_cap = (target_limit * 4).min(total_docs).max(1);
    let mut candidate_caps = vec![initial_cap];
    for cap in [10_000usize, 50_000usize, total_docs] {
        let clamped = cap.min(total_docs);
        if clamped > *candidate_caps.last().unwrap() {
            candidate_caps.push(clamped);
        }
    }

    let mut last_page = None;
    for cap in candidate_caps {
        let top_docs = searcher.search(&final_query, &TopDocs::with_limit(cap))?;
        let exhausted = top_docs.len() < cap;

        let mut hits: Vec<(i64, Option<String>)> = Vec::with_capacity(top_docs.len());
        for (_score, doc_addr) in top_docs {
            let retrieved: TantivyDocument = searcher.doc(doc_addr)?;
            if let Some(msg_id) = retrieved
                .get_first(fields.message_id)
                .and_then(|v| v.as_u64())
            {
                let body_snip = body_snippet_gen.snippet_from_doc(&retrieved).to_html();
                let snippet_html = if !body_snip.is_empty() {
                    Some(body_snip)
                } else {
                    let subj_snip = subject_snippet_gen.snippet_from_doc(&retrieved).to_html();
                    if !subj_snip.is_empty() {
                        Some(subj_snip)
                    } else {
                        let body_text = retrieved
                            .get_first(fields.body)
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let subj_text = retrieved
                            .get_first(fields.subject)
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        build_fuzzy_snippet(body_text, &highlight_terms)
                            .or_else(|| build_fuzzy_snippet(subj_text, &highlight_terms))
                    }
                };
                hits.push((msg_id as i64, snippet_html));
            }
        }

        let mut page = hydrate_search_results(
            &conn,
            Some(&hits),
            &live_filters,
            &req.sort,
            req.threaded,
            target_limit,
        )?;
        let enough = page.items.len() >= target_limit;
        if !exhausted {
            page.total_is_estimate = true;
        }
        last_page = Some(page);
        if enough || exhausted {
            break;
        }
    }

    Ok(last_page.unwrap())
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn levenshtein_within(a: &str, b: &str, max_dist: usize) -> bool {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.len().abs_diff(b_chars.len()) > max_dist {
        return false;
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];
    for (i, ca) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, cb) in b_chars.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            row_min = row_min.min(curr[j + 1]);
        }
        if row_min > max_dist {
            return false;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()] <= max_dist
}

/// Highlights fuzzy-matched words in `text` (since Tantivy's SnippetGenerator only highlights exact terms).
fn build_fuzzy_snippet(text: &str, query_terms: &[String]) -> Option<String> {
    if text.is_empty() || query_terms.is_empty() {
        return None;
    }
    let clean = text.replace('\n', " ");
    let mut matched_ranges: Vec<(usize, usize)> = Vec::new();

    let mut idx = 0;
    for part in clean.split_inclusive(|c: char| !c.is_alphanumeric()) {
        let word = part.trim_end_matches(|c: char| !c.is_alphanumeric());
        if !word.is_empty() {
            let lower = word.to_lowercase();
            let is_hit = query_terms.iter().any(|qt| {
                let max_d = fuzzy_distance_for_term(qt) as usize;
                lower == *qt || (max_d > 0 && levenshtein_within(&lower, qt, max_d))
            });
            if is_hit {
                matched_ranges.push((idx, idx + word.len()));
            }
        }
        idx += part.len();
    }

    let (first_start, _) = *matched_ranges.first()?;
    // Center a ~150-byte window around the first match on UTF-8 char boundaries
    let mut win_start = first_start.saturating_sub(40);
    while win_start > 0 && !clean.is_char_boundary(win_start) {
        win_start -= 1;
    }
    let mut win_end = (win_start + 155).min(clean.len());
    while win_end < clean.len() && !clean.is_char_boundary(win_end) {
        win_end += 1;
    }

    let mut out = String::new();
    if win_start > 0 {
        out.push('…');
    }
    let mut cursor = win_start;
    for (s, e) in matched_ranges {
        if e <= win_start || s >= win_end {
            continue;
        }
        let cs = s.max(win_start);
        let ce = e.min(win_end);
        if cs > cursor {
            out.push_str(&escape_html(&clean[cursor..cs]));
        }
        out.push_str("<b>");
        out.push_str(&escape_html(&clean[cs..ce]));
        out.push_str("</b>");
        cursor = ce;
    }
    if cursor < win_end {
        out.push_str(&escape_html(&clean[cursor..win_end]));
    }
    if win_end < clean.len() {
        out.push('…');
    }
    Some(out)
}
