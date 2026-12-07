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
#[allow(clippy::too_many_lines)]
fn personal_cli_lifecycle() -> anyhow::Result<()> {
    let Some(home) = std::env::var_os("PERSONAL_MEMORY_TEST_HOME") else {
        return Ok(());
    };
    let port = std::env::var("PERSONAL_MEMORY_TEST_PORT")?;
    ensure!(port.parse::<u16>()? != 6432, "select an isolated test port");
    ensure!(std::env::var_os("HOME").as_ref() != Some(&home) && Path::new(&home).is_absolute());
    let cli = TestCli {
        home: home.into(),
        port,
    };
    let migration = cli.call(&["database", "migrate"], None)?;
    ensure!(
        migration.status.success(),
        "{}",
        String::from_utf8_lossy(&migration.stderr)
    );
    let sample = format!("fixture{}", uuid::Uuid::new_v4().simple());
    let task = cli.json(
        &["create", "task"],
        Some(
            &json!({"title": sample, "body": "sample body", "source": "synthetic",
                     "due_on": "2032-03-01", "tags": ["test"], "priority": 2}),
        ),
    )?;
    let id = task["id"].as_str().context("missing task ID")?;
    let inference = cli.json(
        &["create", "inference"],
        Some(&json!({"title": sample, "body": "sample inference", "source": "synthetic",
                     "verification": "inferred", "links": [{"target": id, "relation": "contradicts"}]})),
    )?;
    let inference_id = inference["id"].as_str().context("missing inference ID")?;
    let restricted = cli.json(
        &["create", "fact"],
        Some(
            &json!({"title": sample, "body": "restricted sample", "source": "synthetic",
                     "sensitivity": "restricted"}),
        ),
    )?;
    let restricted_id = restricted["id"].as_str().context("missing restricted ID")?;
    let records = |args: &[&str]| -> anyhow::Result<usize> {
        Ok(cli
            .json(args, None)?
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
    assert_eq!(records(&["context", &sample])?, 1);
    assert_eq!(records(&["follow-ups", &sample])?, 1);
    assert_eq!(
        records(&["search", "--related-to", id, "--relation", "contradicts"])?,
        1
    );
    let correction = json!({"title": sample, "body": "corrected", "source": "synthetic",
                            "status": "completed", "verification": "verified"});
    let invalid_revision = json!({"title": sample, "body": "invalid link", "source": "synthetic",
                                  "links": [{"target": uuid::Uuid::nil(), "relation": "related"}]});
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
    assert_eq!(cli.json(&["history", id], None)?[0]["body"], "sample body");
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
