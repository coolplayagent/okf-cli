//! Explicit, bounded snapshot synchronization and offline consumption.
use crate::{App, BundleBinding, ReadOptions, Response, ScanBudget};
use okf_core::{reserved, sha256, validate_reserved, Document, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};

pub const MAX_INDEX_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_INDEX_DOCUMENTS: usize = 100_000;
pub const MAX_DIRECTORY_BYTES: usize = 2 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
struct SearchCursor {
    version: u8,
    request: String,
    revision: String,
    offset: usize,
    evaluated_at: chrono::DateTime<chrono::Utc>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexedDocument {
    pub path: String,
    pub hash: String,
    pub raw: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub generation: String,
    pub upstream_revision: Option<String>,
    pub checked_at: String,
    pub documents: Vec<IndexedDocument>,
    /// None identifies a legacy snapshot without directory existence evidence.
    #[serde(default)]
    pub directories: Option<Vec<String>>,
}
#[derive(Debug, Clone)]
pub struct IndexStats {
    pub generation: String,
    pub upstream_revision: Option<String>,
    pub checked_at: String,
    pub documents: usize,
    pub concepts: usize,
    pub bytes: usize,
}
#[derive(Debug)]
pub struct IndexVerification {
    pub generation: String,
    pub documents_total: usize,
    pub documents_checked: usize,
    pub bytes_checked: usize,
    pub complete: bool,
    pub failures: usize,
    pub findings: Vec<(String, Error)>,
    pub interruption: Option<Error>,
}

pub fn index_generation<'a>(
    revision: Option<&str>,
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<String> {
    Ok(sha256(
        &serde_json::to_vec(&(revision, entries.into_iter().collect::<Vec<_>>()))
            .map_err(Error::io)?,
    ))
}

pub fn inventory_generation<'a>(
    revision: Option<&str>,
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    directories: &[String],
) -> Result<String> {
    let content = index_generation(revision, entries)?;
    if directories.is_empty() {
        return Ok(content);
    }
    Ok(sha256(
        &serde_json::to_vec(&(content, directories)).map_err(Error::io)?,
    ))
}

pub trait Index {
    /// None means unavailable or invalidated derived data: use the raw scan.
    fn lexical(
        &self,
        _key: &str,
        _request: &crate::LexicalRequest<'_>,
    ) -> Result<Option<crate::LexicalSelection>> {
        Ok(None)
    }
    fn candidates(
        &self,
        _key: &str,
        _request: &crate::CandidateRequest<'_>,
    ) -> Result<Option<crate::CandidateSelection>> {
        Err(Error::new(
            "UNSUPPORTED_CAPABILITY",
            "candidate retrieval is unavailable",
            2,
        ))
    }
    fn load(&self, key: &str) -> Result<Option<Snapshot>>;
    /// Metadata and counts only; does not load or verify document bodies.
    fn stats(&self, key: &str) -> Result<Option<IndexStats>>;
    /// Header and requested document are read in one transaction.
    fn read(&self, key: &str, path: &str) -> Result<Option<Snapshot>>;
    /// Read at most `limit` concepts from the expected generation, ordered by path.
    fn search(&self, key: &str, generation: &str, limit: usize) -> Result<Option<Snapshot>>;
    fn scoped_stats(&self, key: &str, directory: Option<&str>) -> Result<Option<IndexStats>> {
        if directory.is_some() {
            return Err(Error::new(
                "UNSUPPORTED_CAPABILITY",
                "index directory selection is unavailable",
                2,
            ));
        }
        self.stats(key)
    }
    fn scoped_search(
        &self,
        key: &str,
        generation: &str,
        limit: usize,
        directory: Option<&str>,
    ) -> Result<Option<Snapshot>> {
        if directory.is_some() {
            return Err(Error::new(
                "UNSUPPORTED_CAPABILITY",
                "index directory selection is unavailable",
                2,
            ));
        }
        self.search(key, generation, limit)
    }
    /// Inspect a bounded inventory in one snapshot, retaining findings and progress on interruption.
    fn verify(
        &self,
        key: &str,
        limit: usize,
        control: &crate::RequestControl,
    ) -> Result<Option<IndexVerification>>;
    /// Compare-and-swap publication. Incomplete scans must never call this method.
    fn publish(&self, key: &str, expected: Option<&str>, snapshot: &Snapshot) -> Result<()>;
    fn publish_controlled(
        &self,
        key: &str,
        expected: Option<&str>,
        snapshot: &Snapshot,
        control: &crate::RequestControl,
    ) -> Result<()> {
        control.check()?;
        self.publish(key, expected, snapshot)
    }
    fn clear(&self, key: &str) -> Result<()>;
}
impl BundleBinding {
    pub fn index_key(&self) -> String {
        sha256(
            format!(
                "{}\0{}\0{}\0{}\0{}",
                self.id,
                self.kind,
                self.root,
                self.scope,
                self.git
                    .as_ref()
                    .map(|g| g.bundle_path.as_str())
                    .unwrap_or("")
            )
            .as_bytes(),
        )
    }
}
impl App<'_> {
    pub fn sync(&self, name: &str, options: &ReadOptions, index: &dyn Index) -> Result<Response> {
        let binding = self.binding(name)?;
        let key = binding.index_key();
        let previous = index.stats(&key)?;
        let mut response = Response::new(
            "sync",
            json!({"published":false,"previous_generation":previous.as_ref().map(|s| &s.generation)}),
        );
        let mut scan = ScanBudget::new(options.max_scan, self.control);
        let mut queue = VecDeque::from([String::new()]);
        let mut documents = BTreeMap::new();
        let mut directories = std::collections::BTreeSet::new();
        let mut directory_bytes = 0;
        let mut bytes = 0;
        let mut complete = true;
        'scan: while let Some(directory) = queue.pop_front() {
            let listing = match self.reader.list(&binding, &directory, &mut scan) {
                Ok(listing) => listing,
                Err(error) => {
                    response.issue(&error, &format!("@{name}/{directory}"));
                    complete = false;
                    break;
                }
            };
            if !listing.complete {
                complete = false;
                response.partial("SCAN_LIMIT", "incomplete scan; previous index retained");
            }
            for entry in listing.entries {
                if okf_core::excluded_path(&entry.path) {
                    continue;
                }
                if entry.directory {
                    // Bound both storage and subsequent offline graph resolution.
                    let size = serde_json::to_vec(&entry.path).map_err(Error::io)?.len() + 1;
                    if size > MAX_DIRECTORY_BYTES.saturating_sub(directory_bytes + 2)
                        || directories.len() >= MAX_INDEX_DOCUMENTS
                    {
                        complete = false;
                        response.partial(
                            "INDEX_LIMIT",
                            "directory inventory exceeds count or byte budget",
                        );
                        break 'scan;
                    }
                    directory_bytes += size;
                    directories.insert(entry.path.clone());
                    queue.push_back(entry.path);
                    continue;
                }
                match self
                    .reader
                    .read(&binding, &entry.path, 2 * 1024 * 1024, self.control)
                    .and_then(|raw| {
                        if reserved(&entry.path) {
                            validate_reserved(&entry.path, &raw)?;
                        } else {
                            okf_core::classify(&entry.path, &raw)?;
                        }
                        Ok(raw)
                    }) {
                    Ok(raw) => {
                        if entry.path == "index.md" {
                            let metadata = okf_core::BundleMetadata::parse(&raw)?;
                            response.diagnostics.extend(metadata.diagnostics());
                            response.data["bundle_metadata"] = json!(metadata.fields);
                        }
                        if raw.len() > MAX_INDEX_BYTES - bytes {
                            complete = false;
                            response.partial(
                                "INDEX_LIMIT",
                                "index exceeds 64 MiB; previous index retained",
                            );
                            break 'scan;
                        }
                        bytes += raw.len();
                        documents.insert(
                            entry.path.clone(),
                            IndexedDocument {
                                path: entry.path,
                                hash: sha256(raw.as_bytes()),
                                raw,
                            },
                        );
                    }
                    Err(error) => {
                        complete = false;
                        response.issue(&error, &format!("@{name}/{}", entry.path));
                        if crate::interrupted(&error) {
                            break 'scan;
                        }
                    }
                }
            }
        }
        if let Err(error) = self.control.check() {
            complete = false;
            if !response.diagnostics.iter().any(|d| d.code == error.code) {
                response.partial(&error.code, &error.message);
            }
        }
        response.budget = json!({"scan_limit":options.max_scan,"scanned_entries":scan.used(),"index_bytes_limit":MAX_INDEX_BYTES,"index_bytes_used":bytes,
            "directory_bytes_limit":MAX_DIRECTORY_BYTES,"directory_bytes_used":directory_bytes + 2,"indexed_directories":directories.len()});
        response.observe(
            &binding,
            self.now,
            "",
            if complete { "complete" } else { "partial" },
        );
        response.data["documents"] = json!(documents.len());
        if complete {
            let documents: Vec<_> = documents.into_values().collect();
            let revision = binding.git.as_ref().map(|g| g.commit.clone());
            let directories: Vec<_> = directories.into_iter().collect();
            let generation = inventory_generation(
                revision.as_deref(),
                documents.iter().map(|d| (d.path.as_str(), d.hash.as_str())),
                &directories,
            )?;
            let snapshot = Snapshot {
                generation,
                upstream_revision: revision,
                checked_at: self.now.to_rfc3339(),
                documents,
                directories: Some(directories),
            };
            self.control.check()?;
            index.publish_controlled(
                &key,
                previous.as_ref().map(|s| s.generation.as_str()),
                &snapshot,
                self.control,
            )?;
            response.data["published"] = json!(true);
            response.data["generation"] = json!(snapshot.generation);
        }
        Ok(response)
    }

    pub(crate) fn snapshot(
        &self,
        name: &str,
        index: &dyn Index,
    ) -> Result<(BundleBinding, Snapshot)> {
        self.control.check()?;
        let binding = self.binding(name)?;
        let snapshot = index
            .load(&binding.index_key())?
            .ok_or_else(|| Error::new("INDEX_MISSING", "run sync for this bundle first", 3))?;
        self.control.check()?;
        Ok((binding, snapshot))
    }

    pub fn index_status(&self, name: &str, index: &dyn Index) -> Result<Response> {
        self.control.check()?;
        let binding = self.binding(name)?;
        let snapshot = index
            .stats(&binding.index_key())?
            .ok_or_else(|| Error::new("INDEX_MISSING", "run sync for this bundle first", 3))?;
        self.control.check()?;
        Ok(Response::new(
            "index status",
            json!({"generation":snapshot.generation,"documents":snapshot.documents,
            "bytes":snapshot.bytes,"checked_at":snapshot.checked_at,
            "upstream_revision":snapshot.upstream_revision,"matches_binding_revision":snapshot.upstream_revision==binding.git.as_ref().map(|g|g.commit.clone()),
            "view_kind":if binding.git.is_some() {"snapshot"} else {"observed"}}),
        ))
    }

    pub fn index_verify(&self, name: &str, limit: usize, index: &dyn Index) -> Result<Response> {
        self.control.check()?;
        let binding = self.binding(name)?;
        let report = index
            .verify(&binding.index_key(), limit, self.control)?
            .ok_or_else(|| Error::new("INDEX_MISSING", "run sync for this bundle first", 3))?;
        let valid = if report.failures > 0 {
            Some(false)
        } else if report.complete {
            Some(true)
        } else {
            None
        };
        let mut response = Response::new(
            "index verify",
            json!({
                "generation": report.generation, "documents_total": report.documents_total,
                "documents_checked": report.documents_checked, "complete": report.complete,
                "valid": valid, "failures": report.failures,
                "findings_truncated": report.failures > report.findings.len(), "live_files_checked": false
            }),
        );
        for (path, error) in &report.findings {
            response.issue(
                error,
                &if path.is_empty() {
                    format!("@{name}")
                } else {
                    format!("@{name}/{path}")
                },
            );
        }
        if let Some(error) = &report.interruption {
            response.issue(error, &format!("@{name}"));
        }
        if report.complete && report.failures > 0 {
            response.status = "error".into();
            response.exit_code = 5;
        }
        response.budget = json!({"scan_limit":limit,"indexed_documents_scanned":report.documents_checked,
            "index_bytes_limit":MAX_INDEX_BYTES,"index_bytes_checked":report.bytes_checked});
        if report.failures > 0 {
            response
                .next
                .push(json!({"operation":"sync","target":name}));
        }
        Ok(response)
    }

    pub fn indexed_search(
        &self,
        query: &str,
        name: &str,
        options: &ReadOptions,
        index: &dyn Index,
        context: bool,
    ) -> Result<Response> {
        self.indexed_search_filtered(
            query,
            name,
            options,
            index,
            context,
            &crate::SearchFilter::default(),
        )
    }

    pub fn indexed_search_filtered(
        &self,
        query: &str,
        name: &str,
        options: &ReadOptions,
        index: &dyn Index,
        context: bool,
        filter: &crate::SearchFilter,
    ) -> Result<Response> {
        self.indexed_search_bundles_filtered(
            query,
            &[name.to_owned()],
            options,
            index,
            context,
            filter,
        )
    }

    pub fn indexed_search_bundles_filtered(
        &self,
        query: &str,
        selected: &[String],
        options: &ReadOptions,
        index: &dyn Index,
        context: bool,
        filter: &crate::SearchFilter,
    ) -> Result<Response> {
        let mut ranker = okf_core::lexical::Bm25::new(if filter.lexical { query } else { "" });
        let terms: Vec<_> = if filter.lexical {
            ranker.terms.clone()
        } else {
            query.split_whitespace().map(str::to_lowercase).collect()
        };
        filter.validate()?;
        if filter.relations && !context {
            return Err(Error::new(
                "INVALID_ARGUMENT",
                "relations require indexed context",
                2,
            ));
        }
        if filter.lexical && terms.len() > 64 {
            return Err(Error::new(
                "INVALID_ARGUMENT",
                "lexical queries support at most 64 distinct tokens; split the question",
                2,
            ));
        }
        if terms.is_empty() {
            return Err(Error::new("EMPTY_QUERY", "query must not be empty", 2));
        }
        if selected.is_empty() {
            return Err(Error::new(
                "INVALID_ARGUMENT",
                "indexed queries require at least one --bundle",
                2,
            ));
        }
        let mut bindings = self.selected_bindings(selected)?;
        bindings.sort_by(|a, b| a.name.cmp(&b.name));
        let single = bindings.len() == 1;
        let cursor: Option<SearchCursor> = options
            .cursor
            .as_deref()
            .map(okf_core::decode_cursor)
            .transpose()?;
        let request = sha256(&serde_json::to_vec(&json!({"query":query,"context":context,"filter":filter,
            "bundles":bindings.iter().map(|b| (&b.name, &b.id)).collect::<Vec<_>>(),"max_scan":options.max_scan})).map_err(Error::io)?);
        if cursor
            .as_ref()
            .is_some_and(|c| c.version != 1 || c.request != request)
        {
            return Err(Error::new(
                "INVALID_CURSOR",
                "cursor belongs to another query, scope, strategy or scan budget",
                2,
            ));
        }
        let evaluated_at = cursor
            .as_ref()
            .map(|c| c.evaluated_at)
            .or(filter.as_of)
            .unwrap_or(self.now);
        let mut response = Response::new(
            if context { "context" } else { "search" },
            json!({"query":query,"mode":"full_text","items":[],"evaluated_at":evaluated_at.to_rfc3339(),
                "disclosure":if context {"selected_excerpts"} else {"indexed_snippets"}}),
        );
        if !single {
            response.data["generations"] = json!({});
        }
        if filter.evidence {
            response.data["evidence_strategy"] = json!("windows-sources-v1");
        }
        let mut complete = true;
        let mut available = vec![];
        for binding in bindings {
            let result = self
                .control
                .check()
                .and_then(|()| {
                    index.scoped_stats(&binding.index_key(), filter.directory.as_deref())
                })
                .and_then(|stats| {
                    stats.ok_or_else(|| {
                        Error::new("INDEX_MISSING", "run sync for this bundle first", 3)
                    })
                });
            match result {
                Ok(stats) => available.push((binding, stats)),
                Err(error) if single && filter.topic_strategy.is_none() => return Err(error),
                Err(error) => {
                    response.issue(&error, &format!("@{}", binding.name));
                    response.unavailable(&binding, filter.directory.as_deref().unwrap_or(""));
                    complete = false;
                }
            }
        }
        // Round-robin allocation redistributes unused shares from small bundles.
        let mut quotas = vec![0; available.len()];
        let scan_limit = if options.max_scan == usize::MAX {
            available.iter().map(|(_, stats)| stats.concepts).sum()
        } else {
            options.max_scan
        };
        let mut remaining = scan_limit;
        while remaining > 0 {
            let mut allocated = false;
            for ((_, stats), quota) in available.iter().zip(&mut quotas) {
                if remaining > 0 && *quota < stats.concepts {
                    *quota += 1;
                    remaining -= 1;
                    allocated = true;
                }
            }
            if !allocated {
                break;
            }
        }
        let mut candidates = vec![];
        let mut lexical_frequencies = vec![];
        let mut scanned = 0;
        let bundle_count = available.len();
        let mut candidate_rows = 0;
        let mut unused_bodies = 0;
        let mut unused_rows = 0;
        for (position, ((binding, stats), quota)) in available.into_iter().zip(quotas).enumerate() {
            let name = &binding.name;
            // Preserve each bundle's initial fair share. Transfer only unused
            // work to later bundles in canonical alias order, without rescanning.
            let quota = if filter.candidate_budget.is_some() {
                let limit = (quota + unused_bodies).min(stats.concepts);
                unused_bodies = quota + unused_bodies - limit;
                limit
            } else {
                quota
            };
            let row_quota = filter
                .candidate_budget
                .map(|n| n / bundle_count + usize::from(position < n % bundle_count) + unused_rows);
            // A failed adapter call may already have spent its allowance.
            unused_rows = 0;
            let mut candidate_complete = None;
            let mut lexical_selection = None;
            let mut bundle_candidate_rows = 0;
            let result = self
                .control
                .check()
                .and_then(|()| {
                    if filter.lexical_index {
                        if let Some(mut selection) = index.lexical(
                            &binding.index_key(),
                            &crate::LexicalRequest {
                                generation: &stats.generation,
                                terms: &terms,
                                filter,
                                evaluated_at,
                                scan_limit: quota,
                                control: self.control,
                            },
                        )? {
                            let snapshot = Snapshot {
                                documents: std::mem::take(&mut selection.snapshot.documents),
                                ..selection.snapshot.clone()
                            };
                            lexical_selection = Some(selection);
                            return Ok(Some(snapshot));
                        }
                    }
                    if let Some(row_limit) = row_quota {
                        return index
                            .candidates(
                                &binding.index_key(),
                                &crate::CandidateRequest {
                                    generation: &stats.generation,
                                    terms: &terms,
                                    filter,
                                    evaluated_at,
                                    body_limit: quota,
                                    row_limit,
                                    control: self.control,
                                },
                            )
                            .map(|selection| {
                                selection.map(|selection| {
                                    candidate_complete = Some(selection.complete);
                                    bundle_candidate_rows = selection.rows_read;
                                    candidate_rows += selection.rows_read;
                                    selection.snapshot
                                })
                            });
                    }
                    index.scoped_search(
                        &binding.index_key(),
                        &stats.generation,
                        quota,
                        filter.directory.as_deref(),
                    )
                })
                .and_then(|snapshot| {
                    snapshot.ok_or_else(|| {
                        Error::new("INDEX_MISSING", "run sync for this bundle first", 3)
                    })
                });
            let snapshot = match result {
                Ok(snapshot) => snapshot,
                Err(error) if single && filter.topic_strategy.is_none() => return Err(error),
                Err(error) => {
                    response.issue(&error, &format!("@{name}"));
                    response.unavailable(&binding, filter.directory.as_deref().unwrap_or(""));
                    complete = false;
                    continue;
                }
            };
            if let Some(row_limit) = row_quota {
                unused_rows = row_limit.saturating_sub(bundle_candidate_rows);
                unused_bodies += quota.saturating_sub(snapshot.documents.len());
            }
            if single {
                response.data["generation"] = json!(snapshot.generation);
            } else {
                response.data["generations"][name] = json!(snapshot.generation);
            }
            let mut bundle_complete = candidate_complete.unwrap_or(quota >= stats.concepts);
            if !bundle_complete {
                response.issue(
                    &Error::new(
                        if candidate_complete.is_some() {
                            "CANDIDATE_LIMIT"
                        } else {
                            "SCAN_LIMIT"
                        },
                        "indexed query coverage is incomplete; increase scan or candidate budget",
                        7,
                    ),
                    &format!("@{name}"),
                );
            }
            let bundle_start = scanned;
            if let Some(selection) = &lexical_selection {
                scanned += selection.scanned;
                ranker.merge_statistics(&selection.statistics);
            }
            for document in &snapshot.documents {
                if let Err(error) = self.control.check() {
                    bundle_complete = false;
                    response.issue(&error, &format!("@{name}"));
                    break;
                }
                if lexical_selection.is_none() {
                    scanned += 1;
                }
                let doc = match Document::parse(&document.raw) {
                    Ok(doc) => doc,
                    Err(error) if single => return Err(error),
                    Err(error) => {
                        response.issue(&error, &format!("@{name}/{}", document.path));
                        bundle_complete = false;
                        continue;
                    }
                };
                let id = document.path.strip_suffix(".md").unwrap_or(&document.path);
                let card = doc.card(id, evaluated_at);
                if !filter.matches(&serde_json::to_value(&card).map_err(Error::io)?) {
                    continue;
                }
                let metadata = card.search_text();
                let body = &document.raw[doc.body_start..];
                let lower = body.to_lowercase();
                let frequencies = if let Some(selection) = &mut lexical_selection {
                    selection.frequencies.remove(&document.path)
                } else {
                    filter
                        .lexical
                        .then(|| ranker.observe(&card.search_fields_text(), body))
                };
                let matched_terms = frequencies.as_ref().map(|f| ranker.matched_terms(f));
                if matched_terms.as_ref().is_some_and(Vec::is_empty)
                    || (!filter.lexical
                        && !terms
                            .iter()
                            .all(|t| metadata.contains(t) || lower.contains(t)))
                {
                    continue;
                }
                response.diagnostics.extend(self.document_diagnostics(
                    &binding,
                    &document.path,
                    &document.raw,
                    &doc,
                ));
                let score = terms
                    .iter()
                    .map(|t| if metadata.contains(t) { 5 } else { 1 })
                    .sum::<usize>();
                let selection = match crate::excerpts::select(
                    &document.raw,
                    doc.body_start,
                    crate::excerpts::Query {
                        terms: matched_terms.as_deref().unwrap_or(&terms),
                        lexical: filter.lexical,
                        limit: if context { 4096 } else { 512 },
                        context,
                    },
                    self.control,
                ) {
                    Ok(selection) => selection,
                    Err(error) => {
                        bundle_complete = false;
                        response.issue(&error, &format!("@{name}/{}", document.path));
                        break;
                    }
                };
                let (start, end) = (selection.start, selection.end);
                if !selection.sections_complete
                    && !response
                        .diagnostics
                        .iter()
                        .any(|d| d.code == "SECTION_LIMIT")
                {
                    response.partial(
                        "SECTION_LIMIT",
                        "heading inventory truncated; excerpt boundaries may be incomplete",
                    );
                }
                if !selection.candidates_complete
                    && !response
                        .diagnostics
                        .iter()
                        .any(|d| d.code == "EXCERPT_LIMIT")
                {
                    response.partial("EXCERPT_LIMIT", "excerpt candidate budget reached; selected window may omit better evidence; read the indexed document");
                }
                let mut item = serde_json::to_value(card).map_err(Error::io)?;
                item["bundle_id"] = json!(binding.id);
                item["ref"] = json!(format!("@{name}/{id}"));
                item["content_sha256"] = json!(document.hash);
                item["upstream_revision"] = json!(snapshot.upstream_revision);
                item["generation"] = json!(snapshot.generation);
                item["score"] = json!(score);
                item["selection_reason"] =
                    json!("all query terms matched; metadata matches rank above body-only matches");
                if filter.evidence {
                    let evidence = match crate::evidence::collect(
                        crate::evidence::Source {
                            raw: &document.raw,
                            path: &document.path,
                            hash: &document.hash,
                            generation: &snapshot.generation,
                            document: &doc,
                        },
                        &selection,
                        crate::excerpts::Query {
                            terms: matched_terms.as_deref().unwrap_or(&terms),
                            lexical: filter.lexical,
                            limit: if context { 4096 } else { 512 },
                            context,
                        },
                        self.control,
                    ) {
                        Ok(evidence) => evidence,
                        Err(error) => {
                            bundle_complete = false;
                            response.issue(&error, &format!("@{name}/{}", document.path));
                            break;
                        }
                    };
                    if evidence.incomplete
                        && !response
                            .diagnostics
                            .iter()
                            .any(|d| d.code == "EVIDENCE_INCOMPLETE")
                    {
                        response.partial("EVIDENCE_INCOMPLETE", "evidence windows or sources are incomplete; inspect per-item evidence and continue indexed reads");
                    }
                    item["evidence"] = evidence.value;
                }
                if let Some(matched) = matched_terms {
                    item["matched_terms"] = json!(matched);
                    item["selection_reason"] = json!("BM25 over scanned, filtered concepts; partial token match, not semantic entailment");
                }
                let reason = item["selection_reason"].as_str().unwrap_or_default();
                item["selection_reason"] = json!(format!("{reason}; {}", selection.reason));
                item["snippet"] = json!({"path":document.path,"byte_start":start,"byte_end":end,"text":&document.raw[start..end]});
                candidates.push((score as f64, item));
                lexical_frequencies.push(frequencies);
            }
            complete &= bundle_complete;
            indexed_observation(&mut response, &binding, &snapshot, bundle_complete);
            let observation = response.bundles.last_mut().unwrap();
            observation["coverage"]["scope"] = json!(filter.directory.as_deref().unwrap_or(""));
            observation["indexed_documents_scanned"] = json!(scanned - bundle_start);
            if filter.lexical_index {
                observation["lexical_index"] = json!({"backend": if lexical_selection.is_some() {"persisted-v1"} else {"scan"}, "raw_documents_loaded": snapshot.documents.len()});
            }
            observation["scan_limit"] = json!(quota);
            if let Some(row_quota) = row_quota {
                observation["candidate_rows_read"] = json!(bundle_candidate_rows);
                observation["candidate_row_limit"] = json!(row_quota);
            }
        }

        for ((score, item), frequencies) in candidates.iter_mut().zip(lexical_frequencies) {
            if let Some(frequencies) = frequencies {
                *score = ranker.score(&frequencies);
                if filter.topic_strategy.is_some() {
                    let exact = ["id", "title"].into_iter().any(|field| {
                        item[field].as_str().is_some_and(|value| {
                            value.to_lowercase() == query.trim().to_lowercase()
                        })
                    });
                    if exact {
                        *score *= 2.0;
                    }
                    item["exact_name_match"] = json!(exact);
                    item["selection_reason"] = json!(format!(
                        "{}; exact ID/title multiplier {}",
                        item["selection_reason"].as_str().unwrap_or_default(),
                        if exact { 2 } else { 1 }
                    ));
                }
                item["score"] = json!(score);
            }
        }
        candidates.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1["ref"].as_str().cmp(&b.1["ref"].as_str()))
        });
        let total = candidates.len();
        let revision = sha256(
            &serde_json::to_vec(&json!([
                response.data.get("generation"),
                response.data.get("generations"),
                complete,
                candidates
            ]))
            .map_err(Error::io)?,
        );
        let offset = cursor.as_ref().map_or(0, |c| c.offset);
        if cursor.as_ref().is_some_and(|c| c.revision != revision) {
            return Err(Error::new(
                "REVISION_CHANGED",
                "indexed search snapshot or ranking changed; restart the query",
                6,
            ));
        }
        if offset > total {
            return Err(Error::new(
                "INVALID_CURSOR",
                "search offset is outside the result set",
                2,
            ));
        }
        let mut used = 0;
        let mut items = vec![];
        for (_, item) in candidates.into_iter().skip(offset) {
            let size = serde_json::to_vec(&item).map_err(Error::io)?.len();
            if items.len() >= options.limit || size > options.budget.saturating_sub(used) {
                if items.is_empty() && size > options.budget {
                    response.partial("BUDGET_TOO_SMALL", "next result does not fit; increase --budget-bytes or read its original document");
                    response.next.push(json!({"operation":"read","target":item["ref"],"indexed":true,"generation":item["generation"]}));
                }
                break;
            }
            used += size;
            response.next.push(
                json!({"operation":"read","target":item["ref"],"indexed":true,"generation":item["generation"]}),
            );
            items.push(item);
        }
        let next_offset = offset + items.len();
        if next_offset < total {
            let token = okf_core::encode_cursor(&SearchCursor {
                version: 1,
                request,
                revision,
                offset: next_offset,
                evaluated_at,
            })?;
            response.page["has_more"] = json!(true);
            response.page["next_cursor"] = json!(token);
            let mut continuation = json!({"operation":if context {"context"} else {"search"},"query":query,"bundles":selected,"cursor":token,
                "lexical":filter.lexical,"full_text":!context,"content":context,"filters":filter});
            if options.max_scan != usize::MAX {
                continuation["max_scan"] = json!(options.max_scan);
            }
            response.next.push(continuation);
            response.partial(
                "RESULT_LIMIT",
                "more ranked matches are available; continue with the returned cursor",
            );
        }
        if !complete {
            response.next.push(json!({"operation":if context {"context"} else {"search"},"query":query,"bundles":selected,
                "restart":true,"lexical":filter.lexical,"full_text":!context,"content":context,"filters":filter,
                "max_scan":scan_limit.saturating_mul(2).clamp(1, 100_000),
                "candidate_budget":filter.candidate_budget.map(|limit| limit.saturating_mul(2).clamp(1, 1_000_000)),
                "reason":"coverage incomplete; restart with a larger permitted scan budget or a narrower scope; do not reuse the cursor"}));
        }
        response.page["returned"] = json!(items.len());
        response.page["total"] = if complete { json!(total) } else { Value::Null };
        response.data["items"] = json!(items);
        if filter.topic_strategy.is_some() {
            response.data["coverage_complete"] = json!(complete);
        }
        response.data["coverage_gaps"] = json!({"unselected_matches":total.saturating_sub(next_offset),"live_files_checked":false});
        response.budget = json!({"content_bytes_limit":options.budget,"content_bytes_used":used,"scan_limit":scan_limit,"indexed_documents_scanned":scanned});
        if filter.lexical {
            response.data["retrieval_strategy"] = json!("bm25-v1");
            response.data["query_terms"] = json!(terms);
            response.data["ranking_scope"] = json!("scanned_filtered_concepts");
        }
        if let Some(limit) = filter.candidate_budget {
            response.data["retrieval_strategy"] = json!("candidates-v1");
            response.budget["candidate_rows_limit"] = json!(limit);
            response.budget["candidate_rows_read"] = json!(candidate_rows);
        }
        if let Some(directory) = &filter.directory {
            response.data["directory"] = json!(directory);
        }
        if !single {
            response.data["coverage_gaps"]["unavailable_bundles"] = json!(response
                .bundles
                .iter()
                .filter(|b| b["freshness"] == "unknown")
                .map(|b| b["alias"].clone())
                .collect::<Vec<_>>());
            response.budget["scope"] = json!("request");
        }
        response
            .bundles
            .sort_by(|a, b| a["alias"].as_str().cmp(&b["alias"].as_str()));
        if filter.relations {
            self.expand_relations(&mut response, options, evaluated_at, index)?;
        }
        Ok(response)
    }

    pub fn indexed_read(
        &self,
        reference: &str,
        options: &ReadOptions,
        index: &dyn Index,
    ) -> Result<Response> {
        let (name, id) = reference
            .strip_prefix('@')
            .and_then(|s| s.split_once('/'))
            .ok_or_else(|| Error::new("INVALID_REFERENCE", "expected @bundle/path", 2))?;
        let path = okf_core::logical_path(id)?;
        if okf_core::excluded_path(&path) {
            return Err(Error::new(
                "NOT_FOUND",
                "dot paths are outside the bundle",
                3,
            ));
        }
        let path = if path.ends_with(".md") {
            path
        } else {
            format!("{path}.md")
        };
        self.control.check()?;
        let binding = self.binding(name)?;
        let snapshot = index
            .read(&binding.index_key(), &path)?
            .ok_or_else(|| Error::new("INDEX_MISSING", "run sync for this bundle first", 3))?;
        self.control.check()?;
        let doc = snapshot
            .documents
            .iter()
            .find(|d| d.path == path)
            .ok_or_else(|| Error::new("NOT_FOUND", "file absent from index", 3))?;
        let mut start = 0;
        if let Some(token) = &options.cursor {
            let cursor: crate::Cursor = okf_core::decode_cursor(token)?;
            if cursor.bundle_id != binding.id
                || cursor.operation != "indexed_read"
                || cursor.target != path
            {
                return Err(Error::new(
                    "INVALID_CURSOR",
                    "cursor belongs to another request",
                    2,
                ));
            }
            if cursor.revision != snapshot.generation {
                return Err(Error::new(
                    "REVISION_CHANGED",
                    "index was replaced; restart read",
                    6,
                ));
            }
            start = cursor.offset;
        }
        let end = okf_core::prefix_end(&doc.raw, start, options.budget)?;
        let more = end < doc.raw.len();
        let cursor = if more {
            Some(okf_core::encode_cursor(&crate::Cursor {
                bundle_id: binding.id.clone(),
                operation: "indexed_read".into(),
                target: path.clone(),
                revision: snapshot.generation.clone(),
                offset: end,
            })?)
        } else {
            None
        };
        let parsed = okf_core::classify(&path, &doc.raw)?;
        let mut response = Response::new(
            "read",
            json!({"document":{"bundle_id":binding.id,"path":path,"concept_id":if parsed.is_some() {path.strip_suffix(".md")} else {None},"content_sha256":doc.hash,"generation":snapshot.generation,
            "upstream_revision":snapshot.upstream_revision,"byte_start":start,"byte_end":end,"total_bytes":doc.raw.len(),"text":&doc.raw[start..end]}}),
        );
        if let Some(parsed) = parsed {
            response
                .diagnostics
                .extend(self.document_diagnostics(&binding, &path, &doc.raw, &parsed));
        }
        response.page = json!({"returned":1,"total":1,"has_more":more,"next_cursor":cursor});
        response.budget =
            json!({"content_bytes_limit":options.budget,"content_bytes_used":end-start});
        if more {
            response.next.push(
                json!({"operation":"read","target":reference,"indexed":true,"cursor":cursor}),
            );
        }
        indexed_observation(&mut response, &binding, &snapshot, true);
        Ok(response)
    }
}

pub(crate) fn indexed_observation(
    response: &mut Response,
    binding: &BundleBinding,
    snapshot: &Snapshot,
    complete: bool,
) {
    response.bundles.push(json!({"bundle_id":binding.id,"alias":binding.name,"view_kind":if binding.git.is_some() {"snapshot"} else {"observed"},
        "upstream_revision":snapshot.upstream_revision,"index_generation":snapshot.generation,"checked_at":snapshot.checked_at,"freshness":"cached",
        "matches_binding_revision":snapshot.upstream_revision==binding.git.as_ref().map(|g|g.commit.clone()),
        "coverage":{"scope":"","metadata":if complete {"complete"} else {"partial"},"body":"complete","graph":"unknown"}}));
}
