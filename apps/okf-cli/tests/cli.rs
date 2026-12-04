use serde_json::Value;
use std::{
    ffi::OsString,
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::TempDir;

struct Fixture {
    work: TempDir,
    home: TempDir,
}
impl Fixture {
    fn new() -> Self {
        let f = Self {
            work: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(f.work.path().join("knowledge/services")).unwrap();
        fs::write(
            f.work.path().join("knowledge/index.md"),
            "# Handbook\n* [Services](services/)\n",
        )
        .unwrap();
        fs::write(f.work.path().join("knowledge/services/auth.md"),
            "---\ntype: Service\ntitle: 登录服务\ndescription: rate limit and retry\nstale_after: 2000-01-01T00:00:00Z\n---\n# 登录\n每秒最多十次请求。🙂\n").unwrap();
        fs::write(
            f.work.path().join("knowledge/services/billing.md"),
            "---\ntype: Service\ntitle: Billing\n---\nPayment handling.\n",
        )
        .unwrap();
        f
    }
    fn run(&self, args: &[&str]) -> Output {
        self.run_in(self.work.path(), args)
    }
    fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_okf"))
            .current_dir(cwd)
            .env("OKF_HOME", self.home.path())
            .args(["--format", "json"])
            .args(args)
            .output()
            .unwrap()
    }
    fn bind(&self) {
        let out = self.run(&[
            "bundle",
            "add",
            "book",
            "--kind",
            "fs",
            "--path",
            "knowledge",
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
fn value(output: &Output) -> Value {
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn lexical_retrieval_finds_natural_questions_and_preserves_evidence() {
    let f = Fixture::new();
    let raw = "---\ntype: Playbook\ntitle: Token refresh\n---\n# Recovery\n刷新令牌失败时检查客户端凭据。\nCall refreshToken after credentials expire.\n";
    fs::write(f.work.path().join("knowledge/services/token.md"), raw).unwrap();
    f.bind();
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    let strict = value(&f.run(&["search", "如何刷新令牌", "--bundle", "book", "--full-text"]));
    assert!(strict["data"]["items"].as_array().unwrap().is_empty());
    for query in [
        "如何刷新令牌",
        "how can I refresh expired credentials",
        "refresh_token",
    ] {
        let output = f.run(&["search", query, "--bundle", "book", "--lexical"]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let response = value(&output);
        assert_eq!(response["data"]["retrieval_strategy"], "bm25-v1");
        let item = &response["data"]["items"][0];
        assert_eq!(item["ref"], "@book/services/token", "{response}");
        assert!(item["score"].as_f64().unwrap() > 0.0);
        let start = item["snippet"]["byte_start"].as_u64().unwrap() as usize;
        let end = item["snippet"]["byte_end"].as_u64().unwrap() as usize;
        assert_eq!(item["snippet"]["text"], &raw[start..end]);
        let read = value(&f.run(&[
            "read",
            "@book/services/token",
            "--indexed",
            "--generation",
            item["generation"].as_str().unwrap(),
        ]));
        assert_eq!(
            read["data"]["document"]["content_sha256"],
            item["content_sha256"]
        );
        assert_eq!(read["data"]["document"]["text"], raw);
    }
    fs::rename(
        f.work.path().join("knowledge"),
        f.work.path().join("offline"),
    )
    .unwrap();
    let response = value(&f.run(&[
        "context",
        "--query",
        "如何刷新令牌",
        "--bundle",
        "book",
        "--lexical",
    ]));
    assert_eq!(response["status"], "ok");
    assert_eq!(response["data"]["items"][0]["ref"], "@book/services/token");
    let missing = value(&f.run(&[
        "search",
        "quantum entanglement",
        "--bundle",
        "book",
        "--lexical",
    ]));
    assert!(missing["data"]["items"].as_array().unwrap().is_empty());
}

#[test]
fn lexical_retrieval_respects_filters_budgets_and_reports_missing_index() {
    let f = Fixture::new();
    f.bind();
    let missing = f.run(&["search", "payment", "--bundle", "book", "--lexical"]);
    assert_eq!(missing.status.code(), Some(3));
    assert_eq!(value(&missing)["data"]["error"]["code"], "INDEX_MISSING");
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    let filtered = value(&f.run(&[
        "search",
        "payment",
        "--bundle",
        "book",
        "--lexical",
        "--type",
        "Metric",
    ]));
    assert!(filtered["data"]["items"].as_array().unwrap().is_empty());
    let partial = f.run(&[
        "search",
        "payment",
        "--bundle",
        "book",
        "--lexical",
        "--max-scan",
        "1",
    ]);
    assert_eq!(partial.status.code(), Some(7));
    let partial = value(&partial);
    assert!(partial["page"]["total"].is_null());
    assert_eq!(partial["budget"]["indexed_documents_scanned"], 1);
    assert!(partial["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "SCAN_LIMIT"));
    assert_eq!(
        f.run(&[
            "search",
            "payment",
            "--bundle",
            "book",
            "--lexical",
            "--candidate-budget",
            "100"
        ])
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        f.run(&["context", "--bundle", "book", "--lexical"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        f.run(&["search", "?!", "--bundle", "book", "--lexical"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn lexical_retrieval_combines_bundles_deterministically() {
    let f = Fixture::new();
    f.bind();
    assert_eq!(
        f.run(&["bundle", "add", "second", "--path", "knowledge"])
            .status
            .code(),
        Some(0)
    );
    for name in ["book", "second"] {
        assert_eq!(f.run(&["sync", name]).status.code(), Some(0));
    }
    let first = value(&f.run(&[
        "search",
        "payment handling",
        "--lexical",
        "--bundle",
        "book",
        "--bundle",
        "second",
    ]));
    let second = value(&f.run(&[
        "search",
        "payment handling",
        "--lexical",
        "--bundle",
        "second",
        "--bundle",
        "book",
    ]));
    assert_eq!(first["data"]["items"], second["data"]["items"]);
    assert_eq!(first["data"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(first["data"]["items"][0]["ref"], "@book/services/billing");
    assert_eq!(first["data"]["items"][1]["ref"], "@second/services/billing");
    let limited = f.run(&[
        "search",
        "payment",
        "--lexical",
        "--bundle",
        "book",
        "--bundle",
        "second",
        "--max-scan",
        "1",
    ]);
    assert_eq!(limited.status.code(), Some(7));
    assert_eq!(value(&limited)["budget"]["indexed_documents_scanned"], 1);
}

#[test]
fn log_code_examples_validate_and_sync_without_false_date_errors() {
    for path in ["log.md", "services/log.md"] {
        let f = Fixture::new();
        let raw = "# Log\n## 2026-11-27\n\nDocumented a Markdown example:\n\n```markdown\n## Example heading\n```\n\n~~~markdown\n## Another example\n~~~\n";
        let log = f.work.path().join("knowledge").join(path);
        fs::write(&log, raw).unwrap();
        f.bind();
        for args in [vec!["validate", "book"], vec!["sync", "book"]] {
            let out = f.run(&args);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{path} {args:?}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
        let reference = format!("@book/{path}");
        let indexed = f.run(&["read", &reference, "--indexed"]);
        assert_eq!(indexed.status.code(), Some(0));
        assert_eq!(value(&indexed)["data"]["document"]["text"], raw);
        let generation = value(&indexed)["data"]["document"]["generation"].clone();

        fs::write(&log, format!("{raw}\n## yesterday\n")).unwrap();
        let invalid = f.run(&["validate", "book"]);
        assert_eq!(invalid.status.code(), Some(1));
        assert!(value(&invalid)["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "INVALID_OKF"));
        let sync = f.run(&["sync", "book"]);
        assert_ne!(sync.status.code(), Some(0));
        assert_eq!(value(&sync)["data"]["published"], false);
        let retained = value(&f.run(&["read", &reference, "--indexed"]));
        assert_eq!(retained["data"]["document"]["generation"], generation);
        assert_eq!(retained["data"]["document"]["text"], raw);
    }
}

#[test]
fn v03_compatibility_live_indexed_and_offline() {
    let f = Fixture::new();
    let root = f.work.path().join("knowledge");
    fs::write(root.join("index.md"), "---\nokf_version: '0.3'\ntitle: Audit\ndescription: Bundle\nlicense: MIT\nx-extra: true\n---\n# Index\n").unwrap();
    fs::write(root.join("README.md"), "# Ordinary documentation\n").unwrap();
    fs::write(
        root.join("services/README.md"),
        "---\ntitle: Documentation\n---\n",
    )
    .unwrap();
    fs::create_dir(root.join(".hidden")).unwrap();
    fs::write(root.join(".hidden/broken.md"), "---\ntype: [\n---\n").unwrap();
    fs::write(
        root.join("services/computation.md"),
        include_str!("fixtures/v03/computation.md"),
    )
    .unwrap();
    for (name, raw) in [
        ("replacement.md", "---\ntype: Note\n---\nnew evidence\n"),
        ("runner.md", "---\ntype: Tool\n---\nrun\n"),
        ("query.sql", "SELECT 1"),
        ("attest.py", "# no execution"),
    ] {
        fs::write(root.join("services").join(name), raw).unwrap();
    }
    f.bind();
    for args in [
        vec!["browse", "@book"],
        vec!["browse", "@book/services"],
        vec!["validate", "book"],
        vec!["search", "Compatibility", "--bundle", "book"],
        vec!["sync", "book"],
    ] {
        let out = f.run(&args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    let checked = value(&f.run(&["validate", "book"]));
    assert_eq!(checked["data"]["concepts"], 5);
    assert!(checked["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d["code"] != "MISSING_RESOURCE"
            && d["code"] != "INVALID_TIMESTAMP"
            && d["code"] != "INVALID_ACTOR"));
    let live = value(&f.run(&["search", "Compatibility", "--bundle", "book"]));
    assert_eq!(live["data"]["items"][0]["trust"], "machine-confirmed");
    assert_eq!(live["data"]["items"][0]["tags"][0], "one,two");
    let graph = value(&f.run(&[
        "neighbors",
        "@book/services/computation",
        "--direction",
        "outgoing",
    ]));
    let edges = graph["data"]["items"].as_array().unwrap();
    for field in [
        "/resource",
        "/sources/resource",
        "/executor/resource",
        "/superseded_by",
    ] {
        assert!(
            edges
                .iter()
                .any(|e| e["evidence"]["reference"]["field"] == field),
            "{graph}"
        );
    }
    assert!(edges
        .iter()
        .all(|e| e["to"] != "@book/services/README.md" && e["to"] != "@book/services/missing.md"));
    assert!(graph["next"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["target"] == "@book/services/replacement.md"));
    fs::rename(&root, f.work.path().join("offline")).unwrap();
    let out = f.run(&[
        "neighbors",
        "@book/services/computation",
        "--direction",
        "outgoing",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(value(&out)["data"]["items"], graph["data"]["items"]);
    let read = f.run(&["read", "@book/README", "--indexed"]);
    assert_eq!(
        read.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&read.stdout)
    );
    assert!(value(&read)["data"]["document"]["concept_id"].is_null());
}

#[test]
fn v03_versioned_resources_replacements_and_nonconcept_shadowing() {
    for version in [None, Some("0.2"), Some("0.3"), Some("99.0")] {
        let f = Fixture::new();
        let root = f.work.path().join("knowledge");
        fs::write(
            root.join("index.md"),
            version
                .map(|v| format!("---\nokf_version: '{v}'\n---\n"))
                .unwrap_or_default(),
        )
        .unwrap();
        fs::write(root.join("services/old.md"), "---\ntype: Attested Computation\nstatus: deprecated\nsuperseded_by: new.md\ncomputation: query.sql\nruntime: sql\nattester: {resource: /attest.py}\nresource: shadow.md\n---\n").unwrap();
        fs::write(
            root.join("new.md"),
            "---\ntype: Note\nstatus: deprecated\nsuperseded_by: /services/old.md\n---\n",
        )
        .unwrap();
        fs::write(root.join("query.sql"), "SELECT 1").unwrap();
        fs::write(root.join("attest.py"), "# attester").unwrap();
        fs::write(root.join("shadow.md"), "---\ntype: Note\n---\n").unwrap();
        fs::write(root.join("services/shadow.md"), "# not a concept\n").unwrap();
        f.bind();
        let validation = value(&f.run(&["validate", "book"]));
        let legacy = version.is_none() || version == Some("0.2");
        assert_eq!(
            validation["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["code"] == "MISSING_RESOURCE"),
            !legacy,
            "{validation}"
        );
        assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
        let graph = value(&f.run(&["neighbors", "@book/services/old", "--direction", "outgoing"]));
        assert_eq!(
            graph["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["code"] == "SUPERSESSION_CYCLE"),
            legacy,
            "{graph}"
        );
        assert!(graph["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["to"] != "@book/shadow.md"));
        assert_eq!(
            graph["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["code"] == "UNKNOWN_OKF_VERSION"),
            version == Some("99.0")
        );
    }
}

#[test]
fn multi_bundle_queries_share_budgets_and_isolate_missing_indexes() {
    let f = Fixture::new();
    for (name, count) in [("large", 5), ("small", 1), ("unsynced", 0)] {
        let directory = f.work.path().join(name);
        fs::create_dir(&directory).unwrap();
        for i in 0..count {
            fs::write(
                directory.join(format!("note{i}.md")),
                format!("---\ntype: Note\ntitle: needle\n---\n{name} evidence {i}\n"),
            )
            .unwrap();
        }
        assert_eq!(
            f.run(&["bundle", "add", name, "--path", name])
                .status
                .code(),
            Some(0)
        );
        if name != "unsynced" {
            assert_eq!(f.run(&["sync", name]).status.code(), Some(0));
            fs::rename(&directory, f.work.path().join(format!("{name}-offline"))).unwrap();
        }
    }
    for command in [
        vec!["search", "needle", "--full-text"],
        vec!["context", "--query", "needle", "--content"],
    ] {
        let mut args = command.clone();
        args.extend(["--bundle", "large", "--bundle", "small", "--max-scan", "2"]);
        let out = f.run(&args);
        assert_eq!(out.status.code(), Some(7));
        let response = value(&out);
        assert_eq!(response["budget"]["indexed_documents_scanned"], 2);
        assert_eq!(response["budget"]["scope"], "request");
        assert_eq!(response["data"]["items"][0]["ref"], "@large/note0");
        assert_eq!(response["data"]["items"][1]["ref"], "@small/note0");
        assert!(response["page"]["total"].is_null());
        assert_eq!(response["bundles"][0]["coverage"]["metadata"], "partial");
        assert_eq!(response["bundles"][1]["coverage"]["metadata"], "complete");
        for item in response["data"]["items"].as_array().unwrap() {
            let read = f.run(&[
                "read",
                item["ref"].as_str().unwrap(),
                "--indexed",
                "--generation",
                item["generation"].as_str().unwrap(),
            ]);
            assert_eq!(read.status.code(), Some(0));
            assert_eq!(
                value(&read)["data"]["document"]["bundle_id"],
                item["bundle_id"]
            );
        }
        let mut reversed = command.clone();
        reversed.extend([
            "--bundle",
            "small",
            "--bundle",
            "large",
            "--bundle",
            "large",
            "--max-scan",
            "2",
        ]);
        assert_eq!(
            value(&f.run(&reversed))["data"]["items"],
            response["data"]["items"]
        );
        args.extend(["--bundle", "unsynced"]);
        let partial = value(&f.run(&args));
        assert_eq!(partial["data"]["items"], response["data"]["items"]);
        assert_eq!(
            partial["data"]["coverage_gaps"]["unavailable_bundles"],
            serde_json::json!(["unsynced"])
        );
        let mut full = command.clone();
        full.extend(["--bundle", "large", "--bundle", "small", "--max-scan", "6"]);
        let complete = f.run(&full);
        assert_eq!(complete.status.code(), Some(0));
        assert_eq!(value(&complete)["page"]["total"], 6);
        full.extend(["--limit", "1", "--budget-bytes", "1"]);
        let empty = f.run(&full);
        assert_eq!(empty.status.code(), Some(7));
        assert_eq!(value(&empty)["page"]["returned"], 0);
        assert_eq!(value(&empty)["budget"]["content_bytes_used"], 0);
        let mut missing = command.clone();
        missing.extend(["--bundle", "unsynced"]);
        assert_eq!(f.run(&missing).status.code(), Some(3));
        assert_eq!(f.run(&command).status.code(), Some(2));
    }
}

#[test]
fn current_verification_is_consistent_in_live_and_persisted_queries() {
    let f = Fixture::new();
    f.bind();
    for (name, verified) in [
        ("old", "{by: 'human:alice', at: '2026-10-01T00:00:00Z'}"),
        ("missing", "{by: 'human:alice'}"),
        ("human", "{by: 'human:alice', at: '2026-11-20T00:00:00Z'}"),
        ("machine", "[{by: 'human:alice', at: '2026-10-01T00:00:00Z'}, {by: 'process:ci', at: '2026-11-21T00:00:00Z'}]"),
    ] {
        fs::write(f.work.path().join(format!("knowledge/{name}.md")),
            format!("---\ntype: Note\ntitle: verification\ngenerated: {{by: agent/1, at: '2026-11-20T00:00:00Z'}}\nverified: {verified}\n---\nverification evidence\n")).unwrap();
    }
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    for offline in [false, true] {
        if offline {
            fs::rename(
                f.work.path().join("knowledge"),
                f.work.path().join("offline"),
            )
            .unwrap();
        }
        for (base, supports_offline) in [
            (&["search", "verification"][..], false),
            (&["search", "verification", "--full-text"][..], true),
            (
                &[
                    "search",
                    "verification",
                    "--full-text",
                    "--candidate-budget",
                    "10000",
                ][..],
                true,
            ),
            (
                &["context", "--query", "verification", "--content"][..],
                true,
            ),
        ] {
            if offline && !supports_offline {
                continue;
            }
            for (tier, expected) in [
                ("unverified", &["missing", "old"][..]),
                ("human-reviewed", &["human"][..]),
                ("machine-confirmed", &["machine"][..]),
            ] {
                let mut args = base.to_vec();
                args.extend(["--bundle", "book", "--trust", tier]);
                let out = f.run(&args);
                assert_eq!(
                    out.status.code(),
                    Some(0),
                    "{:?}: {}",
                    args,
                    String::from_utf8_lossy(&out.stdout)
                );
                let response = value(&out);
                let mut ids: Vec<_> = response["data"]["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| {
                        assert_eq!(i["trust"], tier);
                        i["id"].as_str().unwrap()
                    })
                    .collect();
                ids.sort();
                assert_eq!(ids, expected, "{args:?}, offline={offline}");
            }
        }
    }
}

#[test]
fn lifecycle_filters_use_request_time_in_live_and_offline_queries() {
    let f = Fixture::new();
    f.bind();
    for (name, fields) in [
        ("human", "verified: {by: 'human:alice', at: '2000-01-01T00:00:00Z'}\nstale_after: '2030-01-01T00:00:00Z'\n"),
        ("machine", "verified: {by: 'process:ci', at: '2000-01-01T00:00:00Z'}\nstale_after: '2030-01-01T00:00:00Z'\n"),
        ("unknown", "stale_after: invalid\n"),
        ("unspecified", ""),
    ] {
        fs::write(f.work.path().join(format!("knowledge/{name}.md")),
            format!("---\ntype: Note\ntitle: policy\n{fields}---\npolicy evidence\n")).unwrap();
    }
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    for base in [
        vec!["search", "policy"],
        vec!["search", "policy", "--full-text"],
        vec!["context", "--query", "policy"],
        vec!["context", "--query", "policy", "--content"],
    ] {
        let mut args = base.clone();
        args.extend([
            "--bundle",
            "book",
            "--as-of",
            "2029-12-31T19:00:00-05:00",
            "--trust",
            "human-reviewed",
            "--expiry",
            "expired",
        ]);
        let output = f.run(&args);
        assert_eq!(output.status.code(), Some(0));
        let response = value(&output);
        assert_eq!(
            response["data"]["evaluated_at"],
            "2030-01-01T00:00:00+00:00"
        );
        assert_eq!(response["page"]["returned"], 1);
        assert_eq!(response["data"]["items"][0]["id"], "human");
        assert_ne!(
            response["bundles"][0]["checked_at"],
            response["data"]["evaluated_at"]
        );
        let mut args = base;
        args.extend([
            "--bundle",
            "book",
            "--trust",
            "unverified",
            "--expiry",
            "unknown",
            "--expiry",
            "unspecified",
        ]);
        assert_eq!(value(&f.run(&args))["page"]["returned"], 2);
    }
    fs::rename(
        f.work.path().join("knowledge"),
        f.work.path().join("offline"),
    )
    .unwrap();
    let query = |time| {
        value(&f.run(&[
            "search",
            "policy",
            "--full-text",
            "--bundle",
            "book",
            "--trust",
            "machine-confirmed",
            "--expiry",
            "current",
            "--as-of",
            time,
        ]))
    };
    let before = query("2029-12-31T23:59:59Z");
    let after = query("2030-01-01T00:00:00Z");
    assert_eq!(before["page"]["returned"], 1);
    assert_eq!(after["page"]["returned"], 0);
    assert_eq!(before["data"]["generation"], after["data"]["generation"]);
    for args in [
        vec!["search", "policy", "--as-of", "2030-01-01"],
        vec!["context", "--as-of", "2030-01-01T00:00:00Z"],
        vec!["search", "policy", "--trust", "trusted"],
    ] {
        assert_eq!(f.run(&args).status.code(), Some(2));
    }
}

#[test]
fn warning_gate_distinguishes_complete_counts_from_truncation_and_scan_limits() {
    let f = Fixture::new();
    f.bind();
    let path = f.work.path().join("knowledge/warnings.md");
    fs::write(&path, "---\ntype: Note\ndescription: 123\n---\n").unwrap();
    assert_eq!(f.run(&["validate", "book"]).status.code(), Some(0));
    let rejected = f.run(&["validate", "book", "--max-warnings", "0"]);
    assert_eq!(rejected.status.code(), Some(1));
    let gate = &value(&rejected)["data"]["quality_gate"];
    assert_eq!(gate["passed"], false);
    assert_eq!(gate["warnings_total"], 1);
    assert_eq!(gate["complete"], true);
    assert_eq!(
        f.run(&["validate", "book", "--max-warnings", "1"])
            .status
            .code(),
        Some(0)
    );
    let limited = f.run(&["validate", "book", "--max-warnings", "0", "--max-scan", "1"]);
    assert_eq!(limited.status.code(), Some(7));
    assert!(value(&limited)["data"]["quality_gate"]["passed"].is_null());
    fs::write(
        &path,
        format!(
            "---\ntype: Note\ntags: [{}]\n---\n",
            vec!["123"; 100].join(",")
        ),
    )
    .unwrap();
    for (limit, expected) in [("64", Value::Null), ("0", Value::Bool(false))] {
        let result = f.run(&["validate", "book", "--max-warnings", limit]);
        assert_eq!(result.status.code(), Some(7));
        let gate = &value(&result)["data"]["quality_gate"];
        assert_eq!(gate["warnings_observed"], 64);
        assert!(gate["warnings_total"].is_null());
        assert_eq!(gate["passed"], expected);
    }
    fs::write(&path, "---\ntype: [\n---\n").unwrap();
    let invalid = f.run(&["validate", "book", "--max-warnings", "0"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(value(&invalid)["data"]["quality_gate"]["passed"].is_null());
}

#[test]
fn build_info_does_not_open_runtime_state() {
    let f = Fixture::new();
    let absent = f.work.path().join("absent");
    let output = f.run(&["--home", absent.to_str().unwrap(), "build-info"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(!absent.exists());
    let info = &value(&output)["data"];
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    assert!(info["target"].as_str().unwrap().contains('-'));
}

#[cfg(windows)]
#[test]
fn windows_bundle_roots_hide_the_verbatim_prefix() {
    const VERBATIM: &str = "\\\\?\\";
    let f = Fixture::new();
    f.bind();
    let listed = value(&f.run(&["bundle", "list"]));
    let root = listed["data"]["items"][0]["root"].as_str().unwrap();
    assert!(!root.starts_with(VERBATIM), "{root}");

    let out = f.run(&[
        "--scope",
        "user",
        "bundle",
        "add",
        "ubook",
        "--path",
        "knowledge",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let added = value(&out)["data"]["bundle"]["root"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!added.starts_with(VERBATIM), "{added}");
    let shown = value(&f.run(&["--scope", "user", "bundle", "show", "ubook"]));
    assert!(!shown["data"]["bundle"]["root"]
        .as_str()
        .unwrap()
        .starts_with(VERBATIM));

    let doctor = value(&f.run(&["doctor"]));
    assert!(!doctor["data"]["project"]
        .as_str()
        .unwrap()
        .starts_with(VERBATIM));
}

#[test]
fn invalid_aliases_are_rejected_before_binding() {
    let f = Fixture::new();
    let long = "a".repeat(65);
    for name in [long.as_str(), "has space", "知识"] {
        let out = f.run(&["bundle", "add", name, "--path", "knowledge"]);
        assert_eq!(out.status.code(), Some(2), "{name}");
        assert_eq!(
            value(&out)["data"]["error"]["code"],
            "INVALID_ALIAS",
            "{name}"
        );
    }
    assert!(value(&f.run(&["bundle", "list"]))["data"]["items"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn runtime_home_must_be_absolute_and_overrides_environment() {
    let f = Fixture::new();
    let relative = f.run(&["--home", "relative-home", "doctor"]);
    assert_eq!(relative.status.code(), Some(2));
    assert_eq!(value(&relative)["data"]["error"]["code"], "INVALID_CONFIG");

    let override_home = f.work.path().join("override-home");
    fs::create_dir(&override_home).unwrap();
    let out = f.run(&["--home", override_home.to_str().unwrap(), "doctor"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(value(&out)["data"]["home"], override_home.to_str().unwrap());
}

#[test]
fn local_progressive_read_and_subdirectory_resolution() {
    let f = Fixture::new();
    f.bind();
    let overview = value(&f.run(&["context"]));
    assert_eq!(overview["data"]["items"][0]["name"], "book");
    assert!(!overview.to_string().contains("每秒"));
    let root = value(&f.run(&["browse", "@book"]));
    assert_eq!(root["data"]["index"]["origin"], "authored");
    assert_eq!(root["data"]["items"][0]["kind"], "directory");
    let listing = value(&f.run_in(
        &f.work.path().join("knowledge/services"),
        &["browse", "@book/services"],
    ));
    assert_eq!(listing["data"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(listing["data"]["items"][0]["expiry"], "expired");
    let doc = value(&f.run(&["read", "@book/services/auth"]));
    let raw = fs::read_to_string(f.work.path().join("knowledge/services/auth.md")).unwrap();
    assert_eq!(doc["data"]["document"]["text"], raw);
    assert_eq!(doc["data"]["document"]["byte_end"], raw.len());
    assert_eq!(value(&f.run(&["validate", "book"]))["data"]["failures"], 0);
}

fn add_title_only_concepts(f: &Fixture, entries: &[(&str, &str)]) {
    for (directory, title) in entries {
        let dir = f.work.path().join("knowledge").join(directory);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("note.md"),
            format!("---\ntype: Note\ntitle: {title}\n---\nbody\n"),
        )
        .unwrap();
    }
}

#[test]
fn live_directory_filter_matches_literally_and_rejects_invalid_paths() {
    let f = Fixture::new();
    add_title_only_concepts(
        &f,
        &[
            ("a%b", "needle percent"),
            ("a_b", "needle underscore"),
            ("axb", "needle decoy"),
        ],
    );
    f.bind();

    for (directory, reference) in [
        ("a%b", "@book/a%b/note"),
        ("a_b", "@book/a_b/note"),
        ("axb", "@book/axb/note"),
    ] {
        let response = value(&f.run(&["search", "needle", "--bundle", "book", "--dir", directory]));
        assert_eq!(response["data"]["directory"], directory);
        assert_eq!(response["bundles"][0]["coverage"]["scope"], directory);
        let items = response["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{directory}");
        assert_eq!(items[0]["ref"], reference);
    }

    let trailing = f.run(&["search", "needle", "--bundle", "book", "--dir", "services/"]);
    assert_eq!(trailing.status.code(), Some(0));
    assert!(value(&trailing)["data"]["items"]
        .as_array()
        .unwrap()
        .is_empty());

    for directory in ["services//", "", "a\\b", "/abs"] {
        let out = f.run(&["search", "needle", "--bundle", "book", "--dir", directory]);
        assert_eq!(out.status.code(), Some(2), "{directory}");
        assert_eq!(
            value(&out)["data"]["error"]["code"],
            "INVALID_ARGUMENT",
            "{directory}"
        );
    }
}

#[test]
fn indexed_directory_filter_reports_complete_zero_hits_for_unknown_range() {
    let f = Fixture::new();
    add_title_only_concepts(
        &f,
        &[
            ("a%b", "needle percent"),
            ("a_b", "needle underscore"),
            ("axb", "needle decoy"),
        ],
    );
    f.bind();
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));

    let missing = value(&f.run(&[
        "search",
        "body",
        "--bundle",
        "book",
        "--full-text",
        "--dir",
        "nope",
    ]));
    assert_eq!(missing["status"], "ok");
    assert_eq!(missing["data"]["mode"], "full_text");
    assert_eq!(missing["data"]["directory"], "nope");
    assert!(missing["data"]["items"].as_array().unwrap().is_empty());
    assert_eq!(missing["page"]["total"], 0);
    assert_eq!(missing["bundles"][0]["coverage"]["body"], "complete");
    assert_eq!(missing["bundles"][0]["indexed_documents_scanned"], 0);

    let filtered = value(&f.run(&[
        "search",
        "body",
        "--bundle",
        "book",
        "--full-text",
        "--dir",
        "a%b",
    ]));
    let items = filtered["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["ref"], "@book/a%b/note");
}

#[test]
fn unicode_read_pages_reconstruct_original_and_reject_changed_document() {
    let f = Fixture::new();
    f.bind();
    let mut cursor: Option<String> = None;
    let mut combined = String::new();
    loop {
        let mut args = vec!["read", "@book/services/auth", "--budget-bytes", "17"];
        if let Some(ref cursor) = cursor {
            args.extend(["--cursor", cursor]);
        }
        let out = f.run(&args);
        assert_eq!(out.status.code(), Some(0));
        let page = value(&out);
        combined.push_str(page["data"]["document"]["text"].as_str().unwrap());
        cursor = page["page"]["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        combined,
        fs::read_to_string(f.work.path().join("knowledge/services/auth.md")).unwrap()
    );
    let page = value(&f.run(&["read", "@book/services/auth", "--budget-bytes", "17"]));
    let cursor = page["page"]["next_cursor"].as_str().unwrap();
    fs::write(
        f.work.path().join("knowledge/services/auth.md"),
        "---\ntype: Note\n---\nchanged\n",
    )
    .unwrap();
    let out = f.run(&["read", "@book/services/auth", "--cursor", cursor]);
    assert_eq!(out.status.code(), Some(6));
    assert_eq!(value(&out)["data"]["error"]["code"], "REVISION_CHANGED");
}

#[test]
fn browse_cursor_cannot_cross_bundles_or_directories() {
    let f = Fixture::new();
    f.bind();
    let first = value(&f.run(&["browse", "@book/services", "--limit", "1"]));
    let cursor = first["page"]["next_cursor"].as_str().unwrap();
    let second = value(&f.run(&[
        "browse",
        "@book/services",
        "--limit",
        "1",
        "--cursor",
        cursor,
    ]));
    assert_ne!(
        first["data"]["items"][0]["id"],
        second["data"]["items"][0]["id"]
    );
    let wrong = f.run(&["browse", "@book", "--cursor", cursor]);
    assert_eq!(wrong.status.code(), Some(2));
}

#[test]
fn metadata_search_reports_incomplete_coverage() {
    let f = Fixture::new();
    f.bind();
    let result = f.run(&["search", "登录", "--max-scan", "1"]);
    assert_eq!(result.status.code(), Some(7));
    assert_eq!(
        value(&result)["bundles"][0]["coverage"]["metadata"],
        "partial"
    );
    let result = f.run(&["search", "登录"]);
    assert_eq!(result.status.code(), Some(0));
    assert_eq!(value(&result)["data"]["items"][0]["title"], "登录服务");
}

#[test]
fn malformed_concept_is_diagnosed_and_requires_raw_read() {
    let f = Fixture::new();
    f.bind();
    fs::write(
        f.work.path().join("knowledge/services/bad.md"),
        "---\ntype: [\n---\n",
    )
    .unwrap();
    let browse = value(&f.run(&["browse", "@book/services"]));
    assert_eq!(browse["diagnostics"][0]["code"], "INVALID_OKF");
    assert_eq!(
        f.run(&["read", "@book/services/bad"]).status.code(),
        Some(1)
    );
    assert_eq!(
        f.run(&["read", "@book/services/bad", "--raw"])
            .status
            .code(),
        Some(0)
    );
    let validation = f.run(&["validate", "book"]);
    assert_eq!(validation.status.code(), Some(1));
    assert_eq!(value(&validation)["status"], "error");
}

#[test]
fn remove_preserves_bundle_and_cli_rejects_unimplemented_adapters() {
    let f = Fixture::new();
    f.bind();
    assert_eq!(f.run(&["bundle", "remove", "book"]).status.code(), Some(0));
    assert!(f.work.path().join("knowledge/services/auth.md").exists());
    let unsupported = f.run(&["bundle", "add", "remote", "--kind", "s3"]);
    assert_eq!(unsupported.status.code(), Some(2));
    assert_eq!(
        value(&unsupported)["data"]["error"]["code"],
        "UNSUPPORTED_CAPABILITY"
    );
}

#[test]
fn missing_bundle_path_reports_not_found_without_binding() {
    let f = Fixture::new();
    let out = f.run(&["bundle", "add", "book", "--path", "absent"]);
    assert_eq!(out.status.code(), Some(3));
    let response = value(&out);
    assert_eq!(response["status"], "error");
    assert_eq!(response["data"]["error"]["code"], "NOT_FOUND");
    assert!(response["data"]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("absent"));
    let listed = value(&f.run(&["bundle", "list"]));
    assert!(listed["data"]["items"].as_array().unwrap().is_empty());
}

#[test]
fn argument_errors_and_budget_errors_are_bounded_json() {
    let f = Fixture::new();
    let invalid = f.run(&["browse", "@book", "--limit", "0"]);
    assert_eq!(invalid.status.code(), Some(2));
    assert_eq!(value(&invalid)["status"], "error");
    f.bind();
    let small = f.run(&["browse", "@book/services", "--budget-bytes", "1"]);
    assert_eq!(small.status.code(), Some(7));
    assert_eq!(value(&small)["diagnostics"][0]["code"], "CARD_TOO_LARGE");
    let bounded = f.run(&["read", "@book/services/auth", "--max-output-bytes", "1024"]);
    assert!(bounded.stdout.len() <= 1024);
    let _ = value(&bounded);
}

#[test]
fn traversal_and_arbitrary_cursors_are_rejected() {
    let f = Fixture::new();
    f.bind();
    for reference in [
        "@book/../outside",
        "@book/C:/outside",
        "@book/services\\auth",
    ] {
        assert_eq!(f.run(&["read", reference]).status.code(), Some(2));
    }
    assert_eq!(
        f.run(&["browse", "@book", "--cursor", "🙂"]).status.code(),
        Some(2)
    );
}

#[test]
fn argument_errors_honor_output_limit_and_preserve_error_code() {
    let f = Fixture::new();
    for content in ["认证", "\n", "\t", "\"", "\\"] {
        let long_argument = format!("unknown{}", content.repeat(1000));
        for limit in [
            vec!["--max-output-bytes", "1024"],
            vec!["--max-output-bytes=1024"],
        ] {
            let mut args = limit;
            args.push(&long_argument);
            let output = f.run(&args);
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.len() <= 1024);
            assert_eq!(value(&output)["data"]["error"]["code"], "INVALID_ARGUMENT");
        }
    }
}

fn non_unicode_argument() -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![0xff])
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[0xD800])
    }
}

#[test]
fn non_unicode_arguments_are_bounded_argument_errors() {
    let f = Fixture::new();
    let bad = non_unicode_argument();
    for prefix in [
        vec!["--format", "json"],
        vec!["--format=json"],
        vec!["--format", "json", "read"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_okf"))
            .current_dir(f.work.path())
            .env("OKF_HOME", f.home.path())
            .args(prefix)
            .args(["--max-output-bytes", "1024"])
            .arg(&bad)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.is_empty());
        assert!(output.stdout.len() <= 1024);
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["schema_version"], "2.0");
        assert_eq!(response["command"], "arguments");
        assert_eq!(response["status"], "error");
        assert_eq!(response["data"]["error"]["code"], "INVALID_ARGUMENT");
    }
    let plain = Command::new(env!("CARGO_BIN_EXE_okf"))
        .current_dir(f.work.path())
        .env("OKF_HOME", f.home.path())
        .arg(&bad)
        .output()
        .unwrap();
    assert_eq!(plain.status.code(), Some(2));
    assert!(plain.stdout.is_empty());
    assert!(!plain.stderr.is_empty());
}

#[test]
fn duplicate_aliases_require_scope_and_removal_preserves_other_scope() {
    let f = Fixture::new();
    f.bind();
    assert_eq!(
        f.run(&[
            "--scope",
            "user",
            "bundle",
            "add",
            "book",
            "--path",
            "knowledge"
        ])
        .status
        .code(),
        Some(0)
    );
    let ambiguous = f.run(&["read", "@book/services/auth"]);
    assert_eq!(ambiguous.status.code(), Some(2));
    assert_eq!(
        value(&ambiguous)["data"]["error"]["code"],
        "AMBIGUOUS_BUNDLE"
    );
    for scope in ["project", "user"] {
        assert_eq!(
            f.run(&["--scope", scope, "read", "@book/services/auth"])
                .status
                .code(),
            Some(0)
        );
    }
    assert_eq!(
        f.run(&["--scope", "user", "bundle", "remove", "book"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        f.run(&["read", "@book/services/auth"]).status.code(),
        Some(0)
    );
}

#[test]
fn installed_skill_version_matches_binary() {
    let f = Fixture::new();
    let destination = f.work.path().join("skill");
    let installed = f.run(&["skill", "install", destination.to_str().unwrap()]);
    assert_eq!(installed.status.code(), Some(0));
    let raw = fs::read_to_string(destination.join("SKILL.md")).unwrap();
    let (metadata, _) = okf_core::frontmatter(&raw).unwrap();
    assert_eq!(
        metadata.get("version").and_then(Value::as_str),
        Some(env!("CARGO_PKG_VERSION")),
        "update the Skill frontmatter version when changing the workspace version"
    );
    let info = f.run(&["build-info"]);
    assert_eq!(info.status.code(), Some(0));
    assert_eq!(metadata["version"], value(&info)["data"]["version"]);
}

#[test]
fn skill_install_preserves_existing_contents() {
    let f = Fixture::new();
    let destination = f.work.path().join("skill");
    let path = destination.to_str().unwrap();
    assert_eq!(f.run(&["skill", "install", path]).status.code(), Some(0));
    let skill = destination.join("SKILL.md");
    let reference = destination.join("references/cli-workflows.md");
    assert_eq!(
        fs::read(&reference).unwrap(),
        include_bytes!("../../../skills/okf-cli/references/cli-workflows.md")
    );
    fs::write(&reference, "custom command reference").unwrap();
    fs::write(&skill, "custom skill contents").unwrap();
    assert_eq!(f.run(&["skill", "install", path]).status.code(), Some(5));
    assert_eq!(fs::read_to_string(skill).unwrap(), "custom skill contents");
    assert_eq!(
        fs::read_to_string(&reference).unwrap(),
        "custom command reference"
    );
    fs::remove_file(destination.join("SKILL.md")).unwrap();
    assert_eq!(f.run(&["skill", "install", path]).status.code(), Some(5));
    assert!(!destination.join("SKILL.md").exists());
    assert_eq!(
        fs::read_to_string(reference).unwrap(),
        "custom command reference"
    );
}

#[test]
fn read_preserves_repeated_markdown_suffix_in_concept_identity() {
    let f = Fixture::new();
    f.bind();
    fs::write(
        f.work.path().join("knowledge/services/guide.md.md"),
        "---\ntype: Note\n---\nbody\n",
    )
    .unwrap();
    let listing = value(&f.run(&["browse", "@book/services"]));
    let card = listing["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == "services/guide.md")
        .unwrap();
    let document = value(&f.run(&["read", "@book/services/guide.md.md"]));
    assert_eq!(document["data"]["document"]["concept_id"], card["id"]);
    assert_eq!(document["data"]["card"]["id"], card["id"]);
}

#[test]
fn bundle_registration_uses_bundle_configuration_and_response_fields() {
    let f = Fixture::new();
    let added = f.run(&["bundle", "add", "book", "--path", "knowledge"]);
    assert_eq!(added.status.code(), Some(0));
    let added = value(&added);
    assert_eq!(added["command"], "bundle add");
    assert_eq!(added["data"]["bundle"]["name"], "book");
    assert_eq!(added["schema_version"], "2.0");
    assert!(added.get("sources").is_none());
    let config = fs::read_to_string(f.work.path().join(".okf-cli/config.toml")).unwrap();
    assert!(config.contains("[[bundles]]"));
    let overview = value(&f.run(&["context", "--bundle", "book"]));
    assert_eq!(overview["bundles"][0]["alias"], "book");
    assert!(overview["bundles"][0].get("bundle_id").is_some());
    assert_eq!(
        f.run(&["search", "登录", "--bundle", "book"]).status.code(),
        Some(0)
    );
}

#[test]
fn unsupported_command_and_configuration_names_are_rejected() {
    let f = Fixture::new();
    assert_eq!(f.run(&["source", "list"]).status.code(), Some(2));
    assert_eq!(
        f.run(&["context", "--source", "book"]).status.code(),
        Some(2)
    );
    fs::create_dir_all(f.work.path().join(".okf-cli")).unwrap();
    fs::write(f.work.path().join(".okf-cli/config.toml"), "sources = []\n").unwrap();
    let output = f.run(&["bundle", "list"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(value(&output)["data"]["error"]["code"], "INVALID_CONFIG");
}

#[test]
fn commands_reject_options_that_do_not_apply() {
    let f = Fixture::new();
    for args in [
        vec!["read", "@book/note", "--limit", "1"],
        vec!["read", "@book/note", "--max-scan", "1"],
        vec!["validate", "book", "--limit", "1"],
        vec!["validate", "book", "--budget-bytes", "1024"],
        vec!["validate", "book", "--cursor", "token"],
        vec!["context", "--cursor", "token"],
        vec!["context", "--max-scan", "1"],
        vec!["context", "--query", "auth", "--cursor", "token"],
        vec!["search", "auth", "--cursor", "token"],
        vec!["bundle", "list", "--timeout-ms", "1"],
        vec!["browse", "@book", "--timeout-ms", "0"],
        vec!["read", "@book/note", "--timeout-ms", "3600001"],
    ] {
        let out = f.run(&args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert_eq!(value(&out)["data"]["error"]["code"], "INVALID_ARGUMENT");
    }
    f.bind();
    assert_eq!(
        f.run(&[
            "context",
            "--query",
            "auth",
            "--max-scan",
            "100",
            "--timeout-ms",
            "30000"
        ])
        .status
        .code(),
        Some(0)
    );
}

#[test]
fn incomplete_directory_does_not_issue_or_validate_a_cursor() {
    let f = Fixture::new();
    f.bind();
    let full = value(&f.run(&["browse", "@book/services", "--limit", "1"]));
    let cursor = full["page"]["next_cursor"].as_str().unwrap();
    let out = f.run(&["browse", "@book/services", "--max-scan", "2"]);
    assert_eq!(out.status.code(), Some(7));
    let partial = value(&out);
    assert_eq!(partial["budget"]["scanned_entries"], 2);
    assert!(partial["page"]["next_cursor"].is_null());
    assert_eq!(partial["page"]["has_more"], false);
    assert_eq!(partial["bundles"][0]["coverage"]["metadata"], "partial");
    let out = f.run(&[
        "browse",
        "@book/services",
        "--max-scan",
        "2",
        "--cursor",
        cursor,
    ]);
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(value(&out)["data"]["error"]["code"], "SCAN_LIMIT");
    assert_eq!(
        f.run(&["browse", "@book/services", "--cursor", cursor])
            .status
            .code(),
        Some(0)
    );
}

#[test]
fn multi_bundle_search_keeps_results_when_files_or_roots_fail() {
    let f = Fixture::new();
    f.bind();
    fs::create_dir(f.work.path().join("broken")).unwrap();
    fs::write(
        f.work.path().join("broken/large.md"),
        "x".repeat(2 * 1024 * 1024 + 1),
    )
    .unwrap();
    assert_eq!(
        f.run(&["bundle", "add", "broken", "--path", "broken"])
            .status
            .code(),
        Some(0)
    );
    let out = f.run(&["search", "登录"]);
    assert_eq!(out.status.code(), Some(7));
    let response = value(&out);
    assert_eq!(response["data"]["items"][0]["title"], "登录服务");
    assert!(response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "DOCUMENT_TOO_LARGE" && d["path"] == "@broken/large.md"));
    assert!(!response.to_string().contains("INDEX_PARTIAL"));
    fs::remove_dir_all(f.work.path().join("broken")).unwrap();
    for command in [
        vec!["context"],
        vec!["search", "登录"],
        vec!["context", "--query", "登录"],
    ] {
        let out = f.run(&command);
        assert_eq!(out.status.code(), Some(7));
        let response = value(&out);
        assert_eq!(response["data"]["items"].as_array().unwrap().len(), 1);
        let failed = response["bundles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["alias"] == "broken")
            .unwrap();
        assert_eq!(failed["freshness"], "unknown");
        assert_eq!(failed["coverage"]["metadata"], "unknown");
        assert!(failed["checked_at"].is_null());
    }
    assert_eq!(
        f.run(&["search", "登录", "--bundle", "broken"])
            .status
            .code(),
        Some(3)
    );
}

#[test]
fn corrupt_cache_preserves_read_search_and_browse_results() {
    let f = Fixture::new();
    f.bind();
    fs::write(f.home.path().join("index.sqlite"), "not a SQLite database").unwrap();
    for args in [
        vec!["read", "@book/services/auth"],
        vec!["browse", "@book/services"],
        vec!["search", "登录"],
    ] {
        let out = f.run(&args);
        assert_eq!(out.status.code(), Some(7));
        let response = value(&out);
        assert_eq!(response["status"], "partial");
        assert!(response["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "CACHE_WRITE_FAILED"));
        if args[0] == "read" {
            assert!(response["data"]["document"]["text"]
                .as_str()
                .unwrap()
                .contains("每秒"));
        } else {
            assert!(!response["data"]["items"].as_array().unwrap().is_empty());
        }
    }
    assert_eq!(f.run(&["doctor"]).status.code(), Some(5));
}

#[test]
fn cache_failure_does_not_override_complete_validation_findings() {
    let f = Fixture::new();
    f.bind();
    fs::write(
        f.work.path().join("knowledge/services/bad.md"),
        "---\ntype: [\n---\n",
    )
    .unwrap();
    fs::write(f.home.path().join("index.sqlite"), "corrupt cache").unwrap();
    let output = f.run(&["validate", "book"]);
    assert_eq!(output.status.code(), Some(1));
    let response = value(&output);
    assert_eq!(response["status"], "error");
    assert_eq!(response["data"]["failures"], 1);
    assert_eq!(response["bundles"][0]["coverage"]["metadata"], "complete");
    assert!(response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "CACHE_UNAVAILABLE"));
    let output = f.run(&["validate", "book", "--max-scan", "1"]);
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(value(&output)["status"], "partial");
}

#[test]
fn metadata_warnings_are_consistent_and_do_not_reduce_coverage() {
    let f = Fixture::new();
    f.bind();
    let raw = "---\ntype: Future Concept\ntitle: Warning fixture\nverified: {by: 'human:reviewer', at: 'no timezone'}\nsources: [{id: scope, resource: 'all queries in project X', usage_count: -2}]\nstale_after: 'not-a-date'\nx-custom: {nested: [a, b]}\n---\nExact original body.\n";
    fs::write(f.work.path().join("knowledge/warning.md"), raw).unwrap();
    let mut expected = None;
    for args in [
        vec!["read", "@book/warning"],
        vec!["browse", "@book"],
        vec!["search", "Warning fixture"],
        vec!["context", "--query", "Warning fixture"],
        vec!["validate", "book"],
    ] {
        let output = f.run(&args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let response = value(&output);
        assert_eq!(response["status"], "ok");
        assert_eq!(response["bundles"][0]["coverage"]["metadata"], "complete");
        let warnings = response["diagnostics"].as_array().unwrap();
        assert_eq!(warnings.len(), 3);
        for warning in warnings {
            assert_eq!(warning["severity"], "warning");
            assert_eq!(warning["path"], "@book/warning.md");
            assert!(warning["field"].as_str().unwrap().starts_with('/'));
        }
        if let Some(expected) = &expected {
            assert_eq!(warnings, expected, "{args:?}");
        } else {
            expected = Some(warnings.clone());
        }
        if args[0] == "read" {
            assert_eq!(response["data"]["document"]["text"], raw);
            assert_eq!(response["data"]["card"]["expiry"], "unknown");
        }
        if args[0] == "validate" {
            assert_eq!(response["data"]["warnings"], 3);
            assert_eq!(response["data"]["failures"], 0);
        }
    }
}

#[test]
fn metadata_warnings_coexist_with_structural_errors_and_partial_scans() {
    let f = Fixture::new();
    f.bind();
    fs::write(
        f.work.path().join("knowledge/warning.md"),
        "---\ntype: Note\nstatus: experimental\n---\nbody\n",
    )
    .unwrap();
    fs::write(
        f.work.path().join("knowledge/bad.md"),
        "---\ntype: [\n---\n",
    )
    .unwrap();
    let output = f.run(&["validate", "book"]);
    assert_eq!(output.status.code(), Some(1));
    let response = value(&output);
    assert_eq!(response["data"]["failures"], 1);
    assert_eq!(response["data"]["warnings"], 1);
    assert!(
        response["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "INVALID_OKF"
                && diagnostic["severity"] == "error")
    );
    let output = f.run(&["search", "not found", "--max-scan", "1"]);
    assert_eq!(output.status.code(), Some(7));
    let response = value(&output);
    assert_eq!(response["bundles"][0]["coverage"]["metadata"], "partial");
    assert!(response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| diagnostic["code"] == "SCAN_LIMIT" && diagnostic["severity"] == "error"));
}

#[test]
fn minimal_concepts_and_unknown_extensions_remain_consumable() {
    let f = Fixture::new();
    f.bind();
    fs::write(f.work.path().join("knowledge/minimal.md"), "---\ntype: User Defined Type\nx-extra: {anything: [1, 2]}\n---\n[future link](/not-created.md)\n").unwrap();
    for args in [
        vec!["read", "@book/minimal"],
        vec!["search", "minimal"],
        vec!["validate", "book"],
    ] {
        let output = f.run(&args);
        assert_eq!(output.status.code(), Some(0));
        let response = value(&output);
        let diagnostics = response["diagnostics"].as_array().unwrap();
        if args[0] == "validate" {
            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0]["code"], "BROKEN_LINK");
            assert_eq!(diagnostics[0]["severity"], "warning");
        } else {
            assert!(diagnostics.is_empty());
        }
    }
}

#[test]
fn body_diagnostics_preserve_bytes_and_are_consistent_across_consumption_commands() {
    let f = Fixture::new();
    f.bind();
    let raw = "\u{feff}---\r\ntype: Note\r\nsources: [{id: known, resource: scope}]\r\n---\r\n中文.[^known] Missing.[^missing]\r\n\r\n[^known]: Source\r\n\r\n[escape](../../outside.md) [future](future.md#part)\r\n`[^code]`\r\n";
    fs::write(f.work.path().join("knowledge/services/note.md"), raw).unwrap();
    let mut expected = None;
    for args in [
        vec!["read", "@book/services/note"],
        vec!["browse", "@book/services"],
        vec!["search", "note"],
        vec!["context", "--query", "note"],
    ] {
        let output = f.run(&args);
        assert_eq!(output.status.code(), Some(0));
        let response = value(&output);
        let diagnostics = &response["diagnostics"];
        assert_eq!(diagnostics.as_array().unwrap().len(), 3);
        if let Some(expected) = &expected {
            assert_eq!(diagnostics, expected);
        } else {
            expected = Some(diagnostics.clone());
        }
        for diagnostic in diagnostics.as_array().unwrap() {
            assert_eq!(diagnostic["path"], "@book/services/note.md");
            assert_eq!(diagnostic["severity"], "warning");
            assert!(diagnostic["field"].is_null());
            let start = diagnostic["location"]["byte_start"].as_u64().unwrap() as usize;
            let end = diagnostic["location"]["byte_end"].as_u64().unwrap() as usize;
            assert!(matches!(
                &raw[start..end],
                "[^missing]" | "[escape](../../outside.md)"
            ));
        }
        if args[0] == "read" {
            assert_eq!(response["data"]["document"]["text"], raw);
        }
    }
    let output = f.run(&["validate", "book"]);
    assert_eq!(output.status.code(), Some(0));
    let response = value(&output);
    assert_eq!(response["data"]["warnings"], 4);
    assert_eq!(response["data"]["failures"], 0);
    assert_eq!(response["data"]["link_check"]["complete"], true);
    assert_eq!(response["bundles"][0]["coverage"]["metadata"], "complete");
    assert!(response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "BROKEN_LINK"));
    assert_eq!(
        fs::read(f.work.path().join("knowledge/services/note.md")).unwrap(),
        raw.as_bytes()
    );
}

#[test]
fn validation_checks_authored_indexes_and_does_not_infer_missing_targets_from_partial_scans() {
    let f = Fixture::new();
    f.bind();
    fs::write(f.work.path().join("knowledge/index.md"), "# Index\n[missing](missing.md) [valid][ref] [dir](services/#part)\n\n[ref]: services/auth.md#heading\n").unwrap();
    let complete = f.run(&["validate", "book"]);
    assert_eq!(complete.status.code(), Some(0));
    let response = value(&complete);
    assert_eq!(response["data"]["warnings"], 1);
    assert_eq!(response["diagnostics"][0]["path"], "@book/index.md");
    assert_eq!(response["diagnostics"][0]["code"], "BROKEN_LINK");
    let partial = f.run(&["validate", "book", "--max-scan", "4"]);
    assert_eq!(partial.status.code(), Some(7));
    let response = value(&partial);
    assert_eq!(response["data"]["link_check"]["complete"], false);
    assert_eq!(response["budget"]["links_checked"], 0);
    assert!(!response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "BROKEN_LINK"));
}

#[test]
fn validation_link_limit_does_not_downgrade_completed_metadata_coverage() {
    let f = Fixture::new();
    f.bind();
    let raw = format!(
        "---\ntype: Note\n---\n{}",
        "[link](/services/auth.md) ".repeat(256)
    );
    for index in 0..17 {
        fs::write(
            f.work.path().join(format!("knowledge/note-{index}.md")),
            &raw,
        )
        .unwrap();
    }
    let output = f.run(&["validate", "book"]);
    assert_eq!(output.status.code(), Some(7));
    let response = value(&output);
    assert_eq!(response["budget"]["links_checked"], 4096);
    assert_eq!(response["data"]["link_check"]["complete"], false);
    assert_eq!(response["bundles"][0]["coverage"]["metadata"], "complete");
    assert_eq!(response["diagnostics"][0]["code"], "LINK_LIMIT");
}

#[test]
fn validation_bounds_pending_link_bytes_independently_of_link_count() {
    let f = Fixture::new();
    f.bind();
    let raw = format!(
        "---\ntype: Note\n---\n[link](/services/auth.md#{})",
        "a".repeat(600_000)
    );
    for index in 0..2 {
        fs::write(
            f.work.path().join(format!("knowledge/note-{index}.md")),
            &raw,
        )
        .unwrap();
    }
    let output = f.run(&["validate", "book"]);
    assert_eq!(output.status.code(), Some(7));
    let response = value(&output);
    assert!(response["budget"]["link_bytes_used"].as_u64().unwrap() <= 2 * 1024 * 1024);
    assert!(response["budget"]["links_checked"].as_u64().unwrap() < 4096);
    assert_eq!(response["data"]["link_check"]["complete"], false);
    assert_eq!(response["bundles"][0]["coverage"]["metadata"], "complete");
    assert_eq!(response["diagnostics"][0]["code"], "LINK_LIMIT");
}

#[test]
fn validation_checks_encoded_directories_and_distinguishes_files_from_directories() {
    let f = Fixture::new();
    f.bind();
    fs::create_dir(f.work.path().join("knowledge/folder.md")).unwrap();
    fs::write(f.work.path().join("knowledge/links.md"), "---\ntype: Note\n---\n[missing](gone%2F?q=1#part) [file](/folder.md) [directory](/services/auth.md/) [valid](/folder.md%2F) [dot](/folder.md/.)\n").unwrap();
    let output = f.run(&["validate", "book"]);
    assert_eq!(output.status.code(), Some(0));
    let response = value(&output);
    assert_eq!(response["data"]["warnings"], 3);
    assert_eq!(response["data"]["link_check"]["complete"], true);
    assert!(response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d["code"] == "BROKEN_LINK" && d["severity"] == "warning"));
}

#[test]
fn broken_link_findings_share_the_per_file_body_warning_limit() {
    let f = Fixture::new();
    f.bind();
    for (footnotes, broken) in [(0, 64), (10, 44), (40, 0)] {
        let raw = format!(
            "---\ntype: Note\n---\n{}\n\n{}",
            "[^unknown] ".repeat(footnotes),
            "[missing](/missing.md) ".repeat(100)
        );
        fs::write(f.work.path().join("knowledge/links.md"), raw).unwrap();
        let output = f.run(&["validate", "book"]);
        assert_eq!(output.status.code(), Some(0));
        let response = value(&output);
        let diagnostics = response["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 65);
        assert_eq!(
            diagnostics
                .iter()
                .filter(|d| d["code"] == "BROKEN_LINK")
                .count(),
            broken
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|d| d["code"] == "BODY_DIAGNOSTICS_TRUNCATED")
                .count(),
            1
        );
        assert_eq!(response["data"]["warnings"], 65);
        assert_eq!(response["data"]["link_check"]["complete"], false);
        assert_eq!(response["bundles"][0]["coverage"]["metadata"], "complete");
    }
}

#[test]
fn computation_warnings_are_consistent_and_keep_contracts_consumable() {
    let f = Fixture::new();
    f.bind();
    let raw = "\u{feff}---\r\ntype: Attested Computation\r\nruntime: custom\r\nparameters: [{name: x, type: custom, required: true}, {name: x, type: custom, required: false}]\r\ncomputation: missing/code.py\r\nexecutor: {resource: missing/run.md, receipt: [7]}\r\n---\r\n# Computation\r\n```python\r\nraise RuntimeError('must not execute')\r\n```\r\n\r\n```python\r\nreturn 2\r\n```\r\n";
    fs::write(f.work.path().join("knowledge/compute.md"), raw).unwrap();
    let mut expected = None;
    for args in [
        vec!["read", "@book/compute"],
        vec!["browse", "@book"],
        vec!["search", "compute"],
        vec!["context", "--query", "compute"],
        vec!["validate", "book"],
    ] {
        let output = f.run(&args);
        assert_eq!(output.status.code(), Some(0));
        let response = value(&output);
        assert_eq!(response["status"], "ok");
        assert_eq!(response["bundles"][0]["coverage"]["metadata"], "complete");
        let diagnostics = serde_json::json!(response["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["code"] != "MISSING_RESOURCE")
            .collect::<Vec<_>>());
        assert_eq!(diagnostics.as_array().unwrap().len(), 4);
        if let Some(expected) = &expected {
            assert_eq!(&diagnostics, expected);
        } else {
            expected = Some(diagnostics.clone());
        }
        for diagnostic in diagnostics.as_array().unwrap() {
            assert_eq!(diagnostic["severity"], "warning");
            assert_eq!(diagnostic["path"], "@book/compute.md");
        }
        assert_eq!(diagnostics[0]["code"], "DUPLICATE_PARAMETER_NAME");
        assert_eq!(diagnostics[0]["field"], "/parameters/1/name");
        assert_eq!(diagnostics[1]["field"], "/executor/receipt/0");
        for diagnostic in diagnostics.as_array().unwrap().iter().skip(2) {
            let location = &diagnostic["location"];
            let start = location["byte_start"].as_u64().unwrap() as usize;
            let end = location["byte_end"].as_u64().unwrap() as usize;
            assert!(raw[start..end].starts_with("```python"));
        }
        if args[0] == "read" {
            assert_eq!(response["data"]["document"]["text"], raw);
        }
        if args[0] == "validate" {
            assert_eq!(response["data"]["warnings"], 6);
            assert_eq!(response["data"]["failures"], 0);
        }
    }
    assert_eq!(
        fs::read(f.work.path().join("knowledge/compute.md")).unwrap(),
        raw.as_bytes()
    );
}

#[test]
fn computation_contracts_check_local_resources_without_fetching_uris_or_restricting_unknown_types()
{
    let f = Fixture::new();
    f.bind();
    for raw in [
        "---\ntype: Attested Computation\nruntime: custom\ncomputation: missing/code.sql\nexecutor: {resource: missing/run.md}\nattester: {resource: https://example.invalid/attest.py}\n---\n",
        "---\ntype: Unknown Computation\nruntime: []\nparameters: false\nexecutor: null\n---\n# Computation\n```\n```\n",
    ] {
        fs::write(f.work.path().join("knowledge/compute.md"), raw).unwrap();
        let output = f.run(&["validate", "book"]);
        assert_eq!(output.status.code(), Some(0));
        let response = value(&output);
        if raw.contains("type: Attested Computation") {
            assert_eq!(response["diagnostics"].as_array().unwrap().len(), 2);
            assert!(response["diagnostics"].as_array().unwrap().iter().all(|d| d["code"] == "MISSING_RESOURCE"));
            assert_eq!(response["data"]["resource_check"]["external_skipped"], 1);
        } else {
            assert!(response["diagnostics"].as_array().unwrap().is_empty());
        }
        assert_eq!(response["data"]["failures"], 0);
    }
}

#[test]
fn resource_checks_are_root_relative_bounded_and_do_not_execute_or_decode_assets() {
    let f = Fixture::new();
    f.bind();
    fs::create_dir_all(f.work.path().join("knowledge/assets")).unwrap();
    fs::write(f.work.path().join("knowledge/assets/code.py"), [0xff, 0x00]).unwrap();
    fs::write(f.work.path().join("knowledge/services/compute.md"),"---\ntype: Attested Computation\nruntime: python\ncomputation: assets/code.py\nexecutor: {resource: assets}\nattester: {resource: missing.py}\n---\n").unwrap();
    let output = f.run(&["validate", "book"]);
    assert_eq!(output.status.code(), Some(0));
    let response = value(&output);
    assert_eq!(response["data"]["resource_check"]["complete"], true);
    assert_eq!(response["budget"]["resources_checked"], 3);
    let diagnostics = response["diagnostics"].as_array().unwrap();
    assert!(diagnostics
        .iter()
        .any(|d| d["code"] == "RESOURCE_NOT_A_FILE" && d["field"] == "/executor/resource"));
    assert!(diagnostics
        .iter()
        .any(|d| d["code"] == "MISSING_RESOURCE" && d["field"] == "/attester/resource"));
    let output = f.run(&["validate", "book", "--max-resources", "1"]);
    assert_eq!(output.status.code(), Some(7));
    let response = value(&output);
    assert_eq!(response["data"]["resource_check"]["complete"], false);
    assert_eq!(response["bundles"][0]["coverage"]["metadata"], "complete");
    assert_eq!(response["budget"]["resources_checked"], 1);
    assert!(response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "RESOURCE_LIMIT"));
}

#[test]
fn oversized_cards_do_not_hide_later_results_and_have_consistent_diagnostics() {
    let f = Fixture::new();
    f.bind();
    fs::write(
        f.work.path().join("knowledge/services/aaa.md"),
        format!(
            "---\ntype: Service\ntitle: {}\n---\n",
            "oversize".repeat(1000)
        ),
    )
    .unwrap();
    for args in [
        vec!["browse", "@book/services", "--budget-bytes", "2048"],
        vec!["search", "Service", "--budget-bytes", "2048"],
        vec!["context", "--query", "Service", "--budget-bytes", "2048"],
    ] {
        let output = f.run(&args);
        assert_eq!(output.status.code(), Some(7));
        let response = value(&output);
        assert!(response["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "services/billing"));
        assert!(response["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "CARD_TOO_LARGE" && d["path"] == "@book/services/aaa.md"));
    }
}

#[test]
fn cache_recovery_command_works_when_database_cannot_be_opened() {
    let f = Fixture::new();
    f.bind();
    fs::write(f.home.path().join("index.sqlite"), b"broken").unwrap();
    let output = f.run(&["cache", "reset"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        Path::new(value(&output)["data"]["archive"].as_str().unwrap())
            .join("index.sqlite")
            .exists()
    );
    assert_eq!(
        f.run(&["read", "@book/services/auth"]).status.code(),
        Some(0)
    );
    assert!(f.work.path().join("knowledge/services/auth.md").exists());
}

#[test]
fn indexed_search_and_context_preserve_citations_offline_and_failed_sync_preserves_old_generation()
{
    let f = Fixture::new();
    f.bind();
    let path = f.work.path().join("knowledge/services/auth.md");
    let original = fs::read_to_string(&path).unwrap();
    let synced = value(&f.run(&["sync", "book"]));
    assert_eq!(synced["data"]["published"], true);
    let generation = synced["data"]["generation"].clone();
    let live = value(&f.run(&["search", "每秒"]));
    assert_eq!(live["page"]["returned"], 0);
    for args in [
        vec!["search", "每秒", "--bundle", "book", "--full-text"],
        vec![
            "context",
            "--query",
            "每秒",
            "--bundle",
            "book",
            "--content",
        ],
    ] {
        let output = f.run(&args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let response = value(&output);
        let item = &response["data"]["items"][0];
        assert_eq!(item["expiry"], "expired");
        assert_eq!(item["generation"], generation);
        let snippet = &item["snippet"];
        let start = snippet["byte_start"].as_u64().unwrap() as usize;
        let end = snippet["byte_end"].as_u64().unwrap() as usize;
        assert_eq!(snippet["text"], &original[start..end]);
        assert_eq!(
            item["content_sha256"],
            okf_core::sha256(original.as_bytes())
        );
        assert_eq!(response["bundles"][0]["freshness"], "cached");
    }
    fs::write(&path, "---\ntype: Service\n---\nchanged").unwrap();
    let output = f.run(&["sync", "book", "--max-scan", "1"]);
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(value(&output)["data"]["published"], false);
    assert_eq!(
        value(&f.run(&["index", "status", "book"]))["data"]["generation"],
        generation
    );
    fs::rename(
        f.work.path().join("knowledge"),
        f.work.path().join("offline"),
    )
    .unwrap();
    fs::write(
        f.home.path().join("index.sqlite"),
        b"corrupt unrelated observation cache",
    )
    .unwrap();
    let output = f.run(&["read", "@book/services/auth", "--indexed"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(value(&output)["data"]["document"]["text"], original);
    assert_eq!(
        f.run(&["search", "每秒", "--bundle", "book", "--full-text"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(f.run(&["index", "clear", "book"]).status.code(), Some(0));
    assert_eq!(
        f.run(&["read", "@book/services/auth", "--indexed"])
            .status
            .code(),
        Some(3)
    );
}

#[test]
fn indexed_cursor_rejects_new_generation_and_sync_removes_deleted_documents() {
    let f = Fixture::new();
    f.bind();
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    let first = value(&f.run(&[
        "read",
        "@book/services/auth",
        "--indexed",
        "--budget-bytes",
        "17",
    ]));
    let cursor = first["page"]["next_cursor"].as_str().unwrap();
    let generation = first["data"]["document"]["generation"].as_str().unwrap();
    fs::remove_file(f.work.path().join("knowledge/services/billing.md")).unwrap();
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    assert_eq!(
        f.run(&[
            "read",
            "@book/services/auth",
            "--indexed",
            "--cursor",
            cursor
        ])
        .status
        .code(),
        Some(6)
    );
    assert_eq!(
        f.run(&["read", "@book/services/billing", "--indexed"])
            .status
            .code(),
        Some(3)
    );
    assert_eq!(
        f.run(&[
            "read",
            "@book/services/auth",
            "--indexed",
            "--generation",
            generation
        ])
        .status
        .code(),
        Some(6)
    );
}

#[test]
fn git_cli_refresh_keeps_old_pages_until_explicit_refresh_and_failed_refresh_preserves_binding() {
    let f = Fixture::new();
    let git = |args: &[&str]| {
        let output = Command::new(std::env::var_os("OKF_GIT").unwrap_or_else(|| "git".into()))
            .current_dir(f.work.path())
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "--initial-branch=main"]);
    git(&["add", "knowledge"]);
    git(&["commit", "-m", "first"]);
    let output = f.run(&[
        "bundle",
        "add",
        "book",
        "--kind",
        "git",
        "--path",
        ".",
        "--ref",
        "main",
        "--bundle-path",
        "knowledge",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let pinned = value(&output)["data"]["bundle"]["git"]["commit"].clone();
    let first = value(&f.run(&["read", "@book/services/auth", "--budget-bytes", "17"]));
    let cursor = first["page"]["next_cursor"].as_str().unwrap();
    fs::write(
        f.work.path().join("knowledge/services/auth.md"),
        "---\ntype: Service\n---\nnew",
    )
    .unwrap();
    git(&["add", "knowledge"]);
    git(&["commit", "-m", "second"]);
    let continued = f.run(&["read", "@book/services/auth", "--cursor", cursor]);
    assert_eq!(continued.status.code(), Some(0));
    assert_eq!(value(&continued)["bundles"][0]["upstream_revision"], pinned);
    assert_eq!(value(&continued)["bundles"][0]["view_kind"], "snapshot");
    assert_eq!(f.run(&["bundle", "refresh", "book"]).status.code(), Some(0));
    assert_eq!(
        f.run(&["read", "@book/services/auth", "--cursor", cursor])
            .status
            .code(),
        Some(6)
    );
    git(&["branch", "-m", "renamed"]);
    let before = value(&f.run(&["bundle", "show", "book"]));
    assert_ne!(f.run(&["bundle", "refresh", "book"]).status.code(), Some(0));
    assert_eq!(
        value(&f.run(&["bundle", "show", "book"]))["data"],
        before["data"]
    );
}

#[test]
fn filtered_context_stops_at_peer_sections_and_keeps_code_headings() {
    let f = Fixture::new();
    f.bind();
    let raw = "---\ntype: Runbook\ntitle: recovery\ntags: [ops]\nstatus: stable\n---\n# Parent\n## Recovery\n```python\n# fake heading\nrestart_worker()\n```\n## Unrelated\nnot evidence\n";
    fs::write(f.work.path().join("knowledge/recovery.md"), raw).unwrap();
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    let response = value(&f.run(&[
        "context",
        "--query",
        "restart_worker",
        "--bundle",
        "book",
        "--content",
        "--type",
        "Runbook",
        "--tag",
        "ops",
        "--status",
        "stable",
    ]));
    assert_eq!(response["page"]["returned"], 1);
    let snippet = &response["data"]["items"][0]["snippet"];
    let text = snippet["text"].as_str().unwrap();
    assert!(text.starts_with("## Recovery"));
    assert!(!text.contains("Unrelated"));
    assert_eq!(
        text,
        &raw[snippet["byte_start"].as_u64().unwrap() as usize
            ..snippet["byte_end"].as_u64().unwrap() as usize]
    );
    for mode in [vec![], vec!["--full-text"]] {
        let mut args = vec![
            "search", "recovery", "--bundle", "book", "--type", "Service",
        ];
        args.extend(mode);
        assert_eq!(value(&f.run(&args))["page"]["returned"], 0);
    }
    assert_eq!(f.run(&["context", "--tag", "ops"]).status.code(), Some(2));
}

#[test]
fn indexed_neighbors_report_evidence_cycles_missing_targets_and_limits() {
    let f = Fixture::new();
    f.bind();
    let a="---\ntype: Note\nsources:\n  - resource: b.md\n---\n[B](b.md#heading) [missing](gone.md)\n";
    fs::write(f.work.path().join("knowledge/a.md"), a).unwrap();
    fs::write(
        f.work.path().join("knowledge/b.md"),
        "---\ntype: Note\n---\n# Heading\n[A](a.md)\n",
    )
    .unwrap();
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    fs::rename(
        f.work.path().join("knowledge"),
        f.work.path().join("offline"),
    )
    .unwrap();
    let response = value(&f.run(&["neighbors", "@book/a"]));
    assert_eq!(response["page"]["returned"], 3);
    let edges = response["data"]["items"].as_array().unwrap();
    assert!(edges.iter().all(|e| e["target_exists"] == true));
    assert!(response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "NON_CONCEPT_TARGET"));
    assert!(edges
        .iter()
        .any(|e| e["evidence"]["reference"]["field"] == "/sources/0/resource"));
    let edge = edges
        .iter()
        .find(|e| {
            e["from"] == "@book/a.md" && e["evidence"]["reference"]["kind"] == "markdown_link"
        })
        .unwrap();
    let location = &edge["evidence"]["reference"]["location"];
    assert!(a[location["byte_start"].as_u64().unwrap() as usize
        ..location["byte_end"].as_u64().unwrap() as usize]
        .contains("b.md"));
    assert_eq!(
        value(&f.run(&["neighbors", "@book/a", "--direction", "incoming"]))["page"]["returned"],
        1
    );
    assert_eq!(
        f.run(&["neighbors", "@book/a", "--limit", "1"])
            .status
            .code(),
        Some(7)
    );
    let limited = value(&f.run(&["neighbors", "@book/a", "--max-scan", "1"]));
    assert_eq!(limited["data"]["relationship_check"]["complete"], false);
    assert!(limited["page"]["total"].is_null());
}

#[test]
fn attachment_and_anchor_checks_are_opt_in_and_custom_html_resolves() {
    let f = Fixture::new();
    f.bind();
    fs::write(f.work.path().join("knowledge/links.md"),"---\ntype: Note\n---\n# 中文\n# 中文\n[valid](#%E4%B8%AD%E6%96%87-1) [bad](#absent) [file](asset.bin) [missing](missing.bin) [custom](custom.md#custom)\n").unwrap();
    fs::write(
        f.work.path().join("knowledge/custom.md"),
        "---\ntype: Note\n---\n<a id='custom'></a>\n",
    )
    .unwrap();
    fs::write(f.work.path().join("knowledge/asset.bin"), [0, 255, 128]).unwrap();
    let plain = value(&f.run(&["validate", "book"]));
    assert!(plain["data"]["attachment_check"].is_null());
    let output = f.run(&[
        "validate",
        "book",
        "--attachments",
        "--anchor-style",
        "headings-v1",
    ]);
    assert_eq!(output.status.code(), Some(0));
    let response = value(&output);
    assert_eq!(response["data"]["attachment_check"]["complete"], true);
    assert_eq!(response["data"]["attachment_check"]["checked"], 2);
    assert_eq!(response["data"]["anchor_check"]["skipped"], 0);
    let diagnostics = response["diagnostics"].as_array().unwrap();
    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d["code"] == "MISSING_ANCHOR")
            .count(),
        1
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d["code"] == "MISSING_ATTACHMENT")
            .count(),
        1
    );
    assert_eq!(
        value(&f.run(&["validate", "book", "--attachments", "--max-scan", "1"]))["data"]
            ["attachment_check"]["complete"],
        false
    );
}

#[test]
fn literal_ampersand_html_anchors_are_checked() {
    let f = Fixture::new();
    fs::write(
        f.work.path().join("knowledge/anchors.md"),
        "---\ntype: Note\n---\n[plain](#foo%26bar) [mixed](#a%26b%26tail)\n\n<a id='foo&bar'></a>\n<a name='a&amp;b&tail'></a>\n",
    )
    .unwrap();
    f.bind();
    let output = f.run(&["validate", "book", "--anchor-style", "headings-v1"]);
    assert_eq!(output.status.code(), Some(0));
    let response = value(&output);
    assert_eq!(response["data"]["anchor_check"]["checked"], 2);
    assert_eq!(response["data"]["anchor_check"]["skipped"], 0);
    assert_eq!(response["data"]["anchor_check"]["complete"], true);
    assert!(!response["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "MISSING_ANCHOR"));
}

#[test]
fn image_references_are_checked_when_attachments_are_enabled() {
    let f = Fixture::new();
    f.bind();
    fs::write(
        f.work.path().join("knowledge/images.md"),
        "---\ntype: Note\n---\n![ok](present.png) ![missing](gone.png)\n",
    )
    .unwrap();
    fs::write(f.work.path().join("knowledge/present.png"), [0, 255, 128]).unwrap();
    let plain = value(&f.run(&["validate", "book"]));
    assert!(plain["data"]["attachment_check"].is_null());
    let response = value(&f.run(&["validate", "book", "--attachments"]));
    assert_eq!(
        response["data"]["attachment_check"]["images_included"],
        true
    );
    assert_eq!(response["data"]["attachment_check"]["images_checked"], 2);
    assert_eq!(
        response["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["code"] == "MISSING_IMAGE")
            .count(),
        1
    );
}

#[test]
fn attachment_types_are_reported_for_images_and_files() {
    let f = Fixture::new();
    f.bind();
    fs::write(
        f.work.path().join("knowledge/types.md"),
        "---\ntype: Note\n---\n![p](pic.png) [d](data.csv) [r](report.PDF) [m](missing.json)\n",
    )
    .unwrap();
    fs::write(f.work.path().join("knowledge/pic.png"), [0, 255, 128]).unwrap();
    fs::write(f.work.path().join("knowledge/data.csv"), b"a,b\n1,2\n").unwrap();
    fs::write(f.work.path().join("knowledge/report.PDF"), b"%PDF").unwrap();
    let response = value(&f.run(&["validate", "book", "--attachments"]));
    let types = response["data"]["attachment_check"]["types"]
        .as_array()
        .unwrap();
    let types: Vec<&str> = types.iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(types, vec!["csv", "json", "pdf", "png"]);
}

#[test]
fn external_links_are_reported_without_fetching() {
    let f = Fixture::new();
    f.bind();
    fs::write(
        f.work.path().join("knowledge/links.md"),
        "---\ntype: Note\n---\n[site](https://example.com/a) [other](http://x.test/b) [local](local.md)\n",
    )
    .unwrap();
    fs::write(
        f.work.path().join("knowledge/local.md"),
        "---\ntype: Note\n---\nBody\n",
    )
    .unwrap();
    let response = value(&f.run(&["validate", "book"]));
    assert_eq!(response["data"]["link_check"]["external_links"], 2);
}

#[test]
fn search_orders_before_limiting_and_matches_only_field_values() {
    let f = Fixture::new();
    for name in ["z.md", "y.md", "services/a.md"] {
        fs::write(f.work.path().join("knowledge").join(name),
            "---\ntype: Note\ntitle: needle\ndescription: 'quoted \"token\" and C:\\folder'\n---\nordinary body\n").unwrap();
    }
    f.bind();
    let small = value(&f.run(&["search", "needle", "--bundle", "book", "--limit", "1"]));
    let all = value(&f.run(&["search", "needle", "--bundle", "book", "--limit", "10"]));
    assert_eq!(small["data"]["items"][0]["ref"], "@book/services/a");
    assert_eq!(small["data"]["items"][0], all["data"]["items"][0]);
    assert_eq!(f.run(&["sync", "book"]).status.code(), Some(0));
    for query in ["description", "unverified", "expiry", "null"] {
        for extra in [
            vec![],
            vec!["--full-text"],
            vec!["--full-text", "--candidate-budget", "10000"],
        ] {
            let mut args = vec!["search", query, "--bundle", "book"];
            args.extend(extra);
            let result = f.run(&args);
            assert_eq!(result.status.code(), Some(0));
            assert_eq!(
                value(&result)["data"]["items"],
                serde_json::json!([]),
                "{args:?}"
            );
        }
    }
    for query in ["\"token\"", "C:\\folder"] {
        for extra in [
            vec![],
            vec!["--full-text"],
            vec!["--full-text", "--candidate-budget", "10000"],
        ] {
            let mut args = vec!["search", query, "--bundle", "book"];
            args.extend(extra);
            assert_eq!(
                value(&f.run(&args))["data"]["items"]
                    .as_array()
                    .unwrap()
                    .len(),
                3,
                "{args:?}"
            );
        }
    }
}

#[test]
fn fake_html_anchor_cannot_pass_quality_gate() {
    let f = Fixture::new();
    fs::write(
        f.work.path().join("knowledge/a.md"),
        "---\ntype: Note\n---\n[link](b.md#ghost)\n",
    )
    .unwrap();
    fs::write(
        f.work.path().join("knowledge/b.md"),
        "---\ntype: Note\n---\n<div title='id=\"ghost\"'>text</div>\n",
    )
    .unwrap();
    f.bind();
    let output = f.run(&[
        "validate",
        "book",
        "--anchor-style",
        "headings-v1",
        "--max-warnings",
        "0",
    ]);
    assert_eq!(output.status.code(), Some(7));
    let data = &value(&output)["data"];
    assert_eq!(data["anchor_check"]["skipped"], 1);
    assert_eq!(data["quality_gate"]["passed"], serde_json::Value::Null);
}
