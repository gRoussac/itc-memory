//! Personal memory CLI integration against an explicitly selected test cluster.

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use anyhow::{Context, ensure};
use serde_json::{Value, json};

struct TestCli {
    home: PathBuf,
    port: String,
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
    let lexical = cli.json(&["search", "automobile", "--tag", &tag], None)?;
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
