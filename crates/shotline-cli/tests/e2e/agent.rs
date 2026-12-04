use assert_cmd::Command;
use assert_fs::TempDir;
use assert_fs::prelude::*;
use predicates::prelude::*;

fn shotline(tmp: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("shotline").unwrap();
    cmd.current_dir(tmp.path().join("film"))
        .env("SHOTLINE_HOME", tmp.path().join(".home"))
        .env("SHOTLINE_POLL_MS", "1")
        .env("PATH", "")
        .timeout(std::time::Duration::from_secs(60));
    cmd
}

fn film(tmp: &TempDir) {
    let exe = assert_cmd::cargo::cargo_bin("shotline");
    tmp.child(".home/plugins/fake/shotline-plugin.toml")
        .write_str(&format!(
            "name = \"fake\"\nexec = {:?}\nargs = [\"__fake-plugin\"]\nprotocol = 1\n",
            exe.display().to_string()
        ))
        .unwrap();
    std::fs::create_dir_all(tmp.path().join("film")).unwrap();
    shotline(tmp).args(["init", "."]).assert().success();
    tmp.child("film/shotline.toml")
        .write_str(
            "name = \"Film\"\nplugin = \"fake\"\nmodel = \"fake/video\"\nresolution = \"480P\"\n\
             aspect = \"9:16\"\nduration = 4\n[assistant]\nplugin = \"fake\"\n\
             model = \"fake/chat\"\n",
        )
        .unwrap();
    shotline(tmp)
        .args(["chapter", "add", "One"])
        .assert()
        .success();
    shotline(tmp)
        .args(["shot", "add", "1", "--prompt", "rain"])
        .assert()
        .success();
}

fn jobs(tmp: &TempDir, op: &str) -> usize {
    std::fs::read_dir(tmp.path().join("film/jobs"))
        .map(|d| {
            d.flatten()
                .filter(|e| {
                    std::fs::read_to_string(e.path().join("job.toml"))
                        .is_ok_and(|t| t.contains(&format!("op = \"{op}\"")))
                })
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn the_agent_runs_tools_and_only_prices_a_take() {
    let tmp = TempDir::new().unwrap();
    film(&tmp);
    shotline(&tmp)
        .args([
            "agent",
            "call chapter_add {\"title\":\"Two\"}\ncall take {\"shot\":\"01-010\",\"confirm\":true}",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("→ Adding chapter \"Two\""))
        .stdout(predicate::str::contains("→ Pricing a take of 01-010"))
        .stdout(predicate::str::contains("waiting for you"))
        .stdout(predicate::str::contains("shotline take 01-010 --yes"))
        .stdout(predicate::str::contains("done: "))
        .stdout(predicate::str::contains("· round: 0.002 USD").count(2));
    shotline(&tmp)
        .args(["chapter", "ls"])
        .assert()
        .stdout(predicate::str::contains("Two"));
    // Two chat rounds, each a job in the ledger; no take.
    assert_eq!(jobs(&tmp, "text.chat"), 2);
    assert_eq!(jobs(&tmp, "video.generate"), 0);
    let ledger = std::fs::read_to_string(tmp.path().join("film/.shotline/ledger.jsonl")).unwrap();
    assert!(ledger.contains("text.chat"), "{ledger}");
}

#[test]
fn the_agent_needs_a_model() {
    let tmp = TempDir::new().unwrap();
    film(&tmp);
    tmp.child("film/shotline.toml")
        .write_str("name = \"Film\"\nplugin = \"fake\"\nmodel = \"fake/video\"\n")
        .unwrap();
    shotline(&tmp)
        .args(["agent", "hi"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no model for the agent"));
    shotline(&tmp)
        .args(["agent", "hi", "--plugin", "fake", "--model", "fake/chat"])
        .assert()
        .success()
        .stdout(predicate::str::contains("you said: hi"));
}
