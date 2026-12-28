//! Personal memory CLI integration against an explicitly selected test cluster.

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use anyhow::{Context, ensure};
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use serde_json::{Value, json};

struct TestCli {
    home: PathBuf,
    port: String,
    embedding_port: Option<u16>,
}

impl TestCli {
    fn configured() -> anyhow::Result<Self> {
        let home = std::env::var_os("PERSONAL_MEMORY_TEST_HOME")
            .context("set PERSONAL_MEMORY_TEST_HOME to an isolated test home")?;
        let port = std::env::var("PERSONAL_MEMORY_TEST_PORT")
            .context("set PERSONAL_MEMORY_TEST_PORT to the isolated PostgreSQL port")?;
        ensure!(port.parse::<u16>()? != 6432, "select an isolated test port");
        ensure!(std::env::var_os("HOME").as_ref() != Some(&home) && Path::new(&home).is_absolute());
        let cli = Self {
            home: home.into(),
            port,
            embedding_port: None,
        };
        let migration = cli.call(&["database", "migrate"], None)?;
        ensure!(
            migration.status.success(),
            "{}",
            String::from_utf8_lossy(&migration.stderr)
        );
        Ok(cli)
    }

    fn call(&self, args: &[&str], input: Option<&Value>) -> anyhow::Result<Output> {
        let password =
            std::fs::read_to_string(self.home.join(".config/personal-memory/db-password"))?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_itc-memory"));
        command
            .env("HOME", &self.home)
            .env("ITC_MEMORY_POSTGRES_HOST", "127.0.0.1")
            .env("ITC_MEMORY_POSTGRES_PORT", &self.port)
            .env("ITC_MEMORY_POSTGRES_DB", "personal_memory")
            .env("ITC_MEMORY_POSTGRES_USER", "personal_memory")
            .env("ITC_MEMORY_POSTGRES_PASSWORD", password.trim());
        if let Some(port) = self.embedding_port {
            command.env("ITC_MEMORY_EMBEDDING_PORT", port.to_string());
        }
        if args.first() != Some(&"database") {
            command.arg("memory");
        }
        let mut child = command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(value) = input {
            let mut stdin = child.stdin.take().context("test input pipe missing")?;
            stdin.write_all(value.to_string().as_bytes())?;
        }
        Ok(child.wait_with_output()?)
    }

    fn json(&self, args: &[&str], input: Option<&Value>) -> anyhow::Result<Value> {
        let output = self.call(args, input)?;
        ensure!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}

#[test]
#[ignore = "requires an isolated PostgreSQL cluster"]
fn as_of_returns_the_revision_valid_then() -> anyhow::Result<()> {
    let cli = TestCli::configured()?;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let created = cli.json(
        &["create", "fact"],
        Some(&json!({
            "title": "Historical fixture", "body": "works in the first location",
            "provenance": {"kind": "user_statement"}, "tags": [&tag],
            "valid_from": "2003-01-01", "valid_until": "2004-01-01"
        })),
    )?;
    let id = created["id"].as_str().context("missing record ID")?;
    cli.json(
        &["revise", id, "--version", "1"],
        Some(&json!({
            "body": "works in the second location", "valid_from": "2004-01-01", "valid_until": null
        })),
    )?;

    let before = cli.json(&["search", "--tag", &tag, "--as-of", "2003-12-31"], None)?;
    let after = cli.json(&["search", "--tag", &tag, "--as-of", "2004-01-01"], None)?;
    assert_eq!(before["records"][0]["version"], 1);
    assert_eq!(before["records"][0]["body"], "works in the first location");
    assert_eq!(after["records"][0]["version"], 2);
    assert_eq!(after["records"][0]["body"], "works in the second location");
    assert_eq!(
        cli.json(
            &["context", "Historical fixture", "--as-of", "2003-12-31"],
            None
        )?["groups"]["fact"][0]["version"],
        1
    );
    cli.json(
        &["revise", id, "--version", "2"],
        Some(&json!({"sensitivity": "restricted"})),
    )?;
    assert_eq!(
        cli.json(&["search", "--tag", &tag, "--as-of", "2003-12-31"], None)?["records"],
        json!([])
    );
    cli.json(&["delete", id, "--confirm"], None)?;
    Ok(())
}

#[test]
#[ignore = "requires an isolated PostgreSQL cluster"]
fn query_free_context_balances_categories_under_both_limits() -> anyhow::Result<()> {
    let cli = TestCli::configured()?;
    let long = "Large context entry. ".repeat(110);
    let mut ids = Vec::new();
    for (kind, body, priority) in [
        ("task", long.as_str(), 5),
        ("task", "Short task", 4),
        ("task", "Another task", 3),
        ("person", "Contact", 1),
    ] {
        let input = json!({"title": kind, "body": body, "priority": priority,
            "provenance": {"kind": "observation"}, "valid_from": "2001-01-01", "valid_until": "2002-01-01"});
        let created = cli.json(&["create", kind], Some(&input))?;
        ids.push(
            created["id"]
                .as_str()
                .context("missing record ID")?
                .to_owned(),
        );
    }
    let balanced = cli.json(&["context", "--as-of", "2001-12-31", "--limit", "2"], None)?;
    assert_eq!(balanced["groups"]["person"][0]["body"], "Contact");
    assert_eq!(balanced["groups"]["task"][0]["body"], long);
    let tight = cli.json(
        &[
            "context",
            "--as-of",
            "2001-12-31",
            "--limit",
            "2",
            "--max-bytes",
            "1400",
        ],
        None,
    )?;
    assert_eq!(tight["groups"]["person"][0]["body"], "Contact");
    assert_eq!(tight["groups"]["task"][0]["body"], "Short task");
    assert_eq!(tight["returned"], 2);
    assert_eq!(tight["truncated"], true);
    assert!(serde_json::to_vec_pretty(&tight)?.len() <= 1400);
    for id in ids {
        cli.json(&["delete", &id, "--confirm"], None)?;
    }
    Ok(())
}

#[derive(Default)]
struct MockEmbeddingModel {
    documents: AtomicUsize,
    changed: AtomicBool,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an isolated PostgreSQL cluster"]
async fn semantic_pages_reuse_embeddings_until_revision_or_model_changes() -> anyhow::Result<()> {
    let model = Arc::new(MockEmbeddingModel::default());
    let app = Router::new()
        .route(
            "/api/tags",
            get(|State(model): State<Arc<MockEmbeddingModel>>| async move {
                let digest = if model.changed.load(Ordering::Relaxed) {
                    "new-model"
                } else {
                    "old-model"
                };
                Json(json!({"models": [{"name": "nomic-embed-text:latest", "digest": digest}]}))
            }),
        )
        .route(
            "/api/embed",
            post(
                |State(model): State<Arc<MockEmbeddingModel>>, Json(body): Json<Value>| async move {
                    let inputs = body["input"].as_array().expect("embedding inputs");
                    let docs = inputs
                        .iter()
                        .filter(|input| {
                            input
                                .as_str()
                                .expect("text")
                                .starts_with("search_document:")
                        })
                        .count();
                    model.documents.fetch_add(docs, Ordering::Relaxed);
                    Json(json!({"embeddings": vec![[1.0, 0.0]; inputs.len()]}))
                },
            ),
        )
        .with_state(Arc::clone(&model));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    tokio::task::spawn_blocking(move || verify_embedding_cache(port, &model)).await??;
    server.abort();
    Ok(())
}

fn verify_embedding_cache(port: u16, model: &MockEmbeddingModel) -> anyhow::Result<()> {
    let mut cli = TestCli::configured()?;
    cli.embedding_port = Some(port);
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut ids = Vec::new();
    for title in ["Cache fixture one", "Cache fixture two"] {
        let created = cli.json(
            &["create", "fact"],
            Some(&json!({
                "title": title, "body": "initial body", "provenance": {"kind": "observation"},
                "tags": [&tag]
            })),
        )?;
        ids.push(
            created["id"]
                .as_str()
                .context("missing record ID")?
                .to_owned(),
        );
    }
    let page = cli.json(
        &[
            "search", "fixture", "--mode", "semantic", "--tag", &tag, "--limit", "1",
        ],
        None,
    )?;
    assert_eq!(page["next_offset"], 1);
    assert_eq!(model.documents.load(Ordering::Relaxed), 2);
    cli.json(
        &[
            "search", "fixture", "--mode", "semantic", "--tag", &tag, "--limit", "1", "--offset",
            "1",
        ],
        None,
    )?;
    assert_eq!(model.documents.load(Ordering::Relaxed), 2);
    assert!(
        cli.json(&["show", &ids[0]], None)?
            .get("_embeddings")
            .is_none()
    );
    cli.json(
        &["revise", &ids[0], "--version", "1"],
        Some(&json!({"body": "edited body"})),
    )?;
    cli.json(
        &["search", "fixture", "--mode", "semantic", "--tag", &tag],
        None,
    )?;
    assert_eq!(model.documents.load(Ordering::Relaxed), 3);
    assert!(
        cli.json(&["history", &ids[0]], None)?[0]
            .get("_embeddings")
            .is_none()
    );
    model.changed.store(true, Ordering::Relaxed);
    cli.json(
        &["search", "fixture", "--mode", "semantic", "--tag", &tag],
        None,
    )?;
    assert_eq!(model.documents.load(Ordering::Relaxed), 5);
    for id in ids {
        cli.json(&["delete", &id, "--confirm"], None)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires an isolated PostgreSQL cluster; run explicitly with --ignored"]
#[allow(clippy::too_many_lines)]
fn personal_cli_lifecycle() -> anyhow::Result<()> {
    let cli = TestCli::configured()?;
    let sample = format!("fixture{}", uuid::Uuid::new_v4().simple());
    let original_body = "sample body with context beyond 280 characters ".repeat(9);
    let task = cli.json(
        &["create", "task"],
        Some(&json!({
            "title": sample, "body": original_body,
            "provenance": {"kind": "user_statement", "reference": "fixture"},
            "valid_from": "2025-01-01", "valid_until": "2032-01-01",
            "due_on": "2032-03-01", "tags": ["test"], "priority": 2
        })),
    )?;
    let id = task["id"].as_str().context("missing task ID")?;
    let inference = cli.json(
        &["create", "inference"],
        Some(&json!({
            "title": sample, "body": "sample inference", "provenance": {"kind": "ai_inference"},
            "verification": "inferred", "links": [{"target": id, "relation": "contradicts"}]
        })),
    )?;
    let inference_id = inference["id"].as_str().context("missing inference ID")?;
    let restricted = cli.json(
        &["create", "fact"],
        Some(&json!({
            "title": sample, "body": "restricted sample", "provenance": {"kind": "document"},
            "sensitivity": "restricted"
        })),
    )?;
    let restricted_id = restricted["id"].as_str().context("missing restricted ID")?;
    let records = |args: &[&str]| -> anyhow::Result<usize> {
        Ok(cli.json(args, None)?["records"]
            .as_array()
            .context("expected results")?
            .len())
    };
    assert_eq!(records(&["search", &sample])?, 2);
    assert_eq!(records(&["search", &sample, "--include-restricted"])?, 3);
    assert_eq!(
        records(&["search", &sample, "--verification", "inferred"])?,
        1
    );
    assert_eq!(
        records(&["search", &sample, "--kind", "task", "--tag", "test"])?,
        1
    );
    let context = cli.json(&["context", &sample], None)?;
    assert_eq!(context["returned"], 1);
    assert_eq!(context["groups"]["task"][0]["body"], original_body);
    assert!(cli.json(&["context", "--limit", "3"], None)?["groups"].is_object());
    assert_eq!(
        cli.json(&["context", &sample, "--as-of", "2032-01-01"], None)?["returned"],
        0
    );
    let limited = cli.json(&["context", &sample, "--max-bytes", "512"], None)?;
    assert_eq!(limited["truncated"], true);
    assert!(serde_json::to_vec_pretty(&limited)?.len() <= 512);
    let first = cli.json(&["search", &sample, "--limit", "1"], None)?;
    assert_eq!(first["next_offset"], 1);
    let second = cli.json(&["search", &sample, "--limit", "1", "--offset", "1"], None)?;
    assert_ne!(first["records"][0]["id"], second["records"][0]["id"]);
    assert!(second["next_offset"].is_null());
    assert_eq!(records(&["follow-ups", &sample])?, 1);
    assert_eq!(
        records(&["search", "--related-to", id, "--relation", "contradicts"])?,
        1
    );
    let correction = json!({"body": "corrected", "status": "completed", "verification": "verified",
                            "provenance": {"note": "confirmed"}});
    let invalid_revision = json!({"links": [{"target": uuid::Uuid::nil(), "relation": "related"}]});
    assert!(
        !cli.call(&["revise", id, "--version", "1"], Some(&invalid_revision))?
            .status
            .success()
    );
    assert_eq!(cli.json(&["show", id], None)?["version"], 1);
    assert_eq!(
        cli.json(&["revise", id, "--version", "1"], Some(&correction))?["version"],
        2
    );
    assert!(
        !cli.call(&["revise", id, "--version", "1"], Some(&correction))?
            .status
            .success()
    );
    assert_eq!(records(&["follow-ups", &sample])?, 0);
    let history = cli.json(&["history", id], None)?;
    assert_eq!(history[0]["body"], original_body);
    let updated = &history[1];
    assert_eq!(updated["tags"], json!(["test"]));
    assert_eq!(updated["due_on"], "2032-03-01");
    assert_eq!(updated["valid_until"], "2032-01-01");
    assert!(updated["recorded_at"].as_str().is_some());
    assert_eq!(
        updated["provenance"],
        json!({"kind": "user_statement", "reference": "fixture", "note": "confirmed"})
    );
    cli.json(
        &["revise", inference_id, "--version", "1"],
        Some(&json!({"body": "edited inference"})),
    )?;
    assert_eq!(
        cli.json(&["show", inference_id], None)?["links"][0]["target"],
        id
    );
    assert!(
        cli.json(&["export", "--include-restricted"], None)?
            .as_array()
            .context("expected export array")?
            .iter()
            .any(|entry| entry["id"] == restricted_id)
    );
    assert!(!cli.call(&["delete", id], None)?.status.success());
    cli.json(&["delete", id, "--confirm"], None)?;
    assert!(!cli.call(&["history", id], None)?.status.success());
    assert_eq!(cli.json(&["show", inference_id], None)?["links"], json!([]));
    for id in [inference_id, restricted_id] {
        cli.json(&["delete", id, "--confirm"], None)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires isolated PostgreSQL and the local Ollama embedding model"]
fn semantic_search_ranks_related_meanings() -> anyhow::Result<()> {
    let cli = TestCli::configured()?;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut ids = Vec::new();
    for (title, body, sensitivity) in [
        (
            "Vehicle maintenance",
            "My car needs new tires and an engine oil change.",
            "private",
        ),
        (
            "Kitchen recipe",
            "I bake bread with flour, yeast and water.",
            "private",
        ),
        (
            "Automobile",
            "Automobile maintenance details.",
            "restricted",
        ),
    ] {
        let input = json!({"title": title, "body": body, "sensitivity": sensitivity,
                           "provenance": {"kind": "observation"}, "tags": [&tag]});
        let created = cli.json(&["create", "fact"], Some(&input))?;
        ids.push(created["id"].as_str().context("missing ID")?.to_owned());
    }
    let lexical = cli.json(
        &["search", "automobile", "--mode", "lexical", "--tag", &tag],
        None,
    )?;
    assert_eq!(lexical["records"], json!([]));
    let semantic = cli.json(
        &["search", "automobile", "--mode", "semantic", "--tag", &tag],
        None,
    )?;
    assert_eq!(semantic["records"][0]["id"], ids[0]);
    assert_eq!(semantic["records"][1]["id"], ids[1]);
    assert!(semantic["records"][2].is_null());
    for id in ids {
        cli.json(&["delete", &id, "--confirm"], None)?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an isolated PostgreSQL cluster"]
async fn hybrid_search_fuses_signals_and_falls_back_to_lexical() -> anyhow::Result<()> {
    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                Json(
                    json!({"models": [{"name": "nomic-embed-text:latest", "digest": "hybrid-v1"}]}),
                )
            }),
        )
        .route(
            "/api/embed",
            post(|Json(body): Json<Value>| async move {
                let inputs = body["input"].as_array().expect("embedding inputs");
                let vectors: Vec<[f64; 2]> = inputs
                    .iter()
                    .map(|input| {
                        let text = input.as_str().expect("text");
                        if text.starts_with("search_query:") || text.contains("matching vector") {
                            [1.0, 0.0]
                        } else {
                            [0.0, 1.0]
                        }
                    })
                    .collect();
                Json(json!({"embeddings": vectors}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    tokio::task::spawn_blocking(move || verify_hybrid_search(port)).await??;
    server.abort();
    Ok(())
}

fn verify_hybrid_search(port: u16) -> anyhow::Result<()> {
    let mut cli = TestCli::configured()?;
    cli.embedding_port = Some(port);
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let keyword = format!("hybkw{}", uuid::Uuid::new_v4().simple());
    let mut ids = Vec::new();
    for (title, body) in [
        ("Lexical only", format!("{keyword} unrelated notes")),
        ("Semantic only", "matching vector content".to_owned()),
        ("Both signals", format!("{keyword} matching vector")),
    ] {
        let created = cli.json(
            &["create", "fact"],
            Some(&json!({
                "title": title, "body": body, "provenance": {"kind": "observation"},
                "tags": [&tag]
            })),
        )?;
        ids.push(created["id"].as_str().context("missing ID")?.to_owned());
    }
    let hybrid = cli.json(&["search", &keyword, "--tag", &tag], None)?;
    assert_eq!(hybrid["mode_used"], "hybrid");
    assert_eq!(hybrid["records"][0]["id"], ids[2]);
    assert!(
        hybrid["records"]
            .as_array()
            .context("records")?
            .iter()
            .any(|row| row["id"] == ids[1])
    );

    // Point at an unused port to verify graceful lexical fallback vs strict semantic error.
    let closed_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let closed_port = closed_listener.local_addr()?.port();
    drop(closed_listener);
    cli.embedding_port = Some(closed_port);

    let fallback = cli.json(&["search", &keyword, "--tag", &tag], None)?;
    assert_eq!(fallback["mode_used"], "lexical_fallback");
    assert_eq!(fallback["records"].as_array().context("records")?.len(), 2);

    assert!(
        !cli.call(
            &["search", &keyword, "--mode", "semantic", "--tag", &tag],
            None
        )?
        .status
        .success()
    );

    for id in ids {
        cli.json(&["delete", &id, "--confirm"], None)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires an isolated PostgreSQL cluster"]
fn minimal_create_applies_defaults_and_reports_duplicates() -> anyhow::Result<()> {
    let cli = TestCli::configured()?;
    // UUID-only title: shares no tokens with records left by earlier runs.
    let title = uuid::Uuid::new_v4().simple().to_string();
    let first = cli.json(
        &["create", "fact"],
        Some(&json!({"title": title, "body": "Coffee grinder: grind fine for espresso"})),
    )?;
    let first_id = first["id"].as_str().context("missing first ID")?;
    assert!(first.get("possible_duplicates").is_none());

    let shown = cli.json(&["show", first_id], None)?;
    assert_eq!(shown["provenance"]["kind"], "conversation");
    assert_eq!(shown["status"], "active");
    assert_eq!(shown["verification"], "unverified");
    assert_eq!(shown["sensitivity"], "private");

    let second = cli.json(
        &["create", "fact"],
        Some(&json!({"title": title, "body": "Updated grinder note"})),
    )?;
    let second_id = second["id"].as_str().context("missing second ID")?;
    let dups = second["possible_duplicates"]
        .as_array()
        .context("expected possible_duplicates array")?;
    assert!(dups.iter().any(|row| row["id"] == first_id));
    assert_eq!(dups[0]["version"], 1);
    assert!(second["hint"].as_str().is_some());

    // Short titles have no tokens of 3+ characters; exact matches still count.
    let short_title = uuid::Uuid::new_v4().simple().to_string()[..2].to_owned();
    let short_first = cli.json(
        &["create", "fact"],
        Some(&json!({"title": short_title, "body": "Short title duplicate check"})),
    )?;
    let short_first_id = short_first["id"].as_str().context("missing short ID")?;
    let short_second = cli.json(
        &["create", "fact"],
        Some(&json!({"title": short_title.to_lowercase(), "body": "Same short title"})),
    )?;
    let short_second_id = short_second["id"].as_str().context("missing short ID")?;
    let short_dups = short_second["possible_duplicates"]
        .as_array()
        .context("expected possible_duplicates for short exact title")?;
    assert!(short_dups.iter().any(|row| row["id"] == short_first_id));

    for id in [first_id, second_id, short_first_id, short_second_id] {
        cli.json(&["delete", id, "--confirm"], None)?;
    }
    Ok(())
}
