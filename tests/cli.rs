#[cfg(target_os = "linux")]
mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

fn workspace() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("open-colloquium-cli-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Returns (success, stdout, stderr).
fn cli(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_open-colloquium"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let (success, stdout, stderr) = cli(dir, args);
    assert!(success, "{args:?}: {stderr}");
    stdout
}

fn aliases(packet: &str) -> Vec<String> {
    packet
        .lines()
        .filter_map(|line| line.strip_prefix("## Draft "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn full_manual_round() {
    let dir = workspace();
    let project = ok(&dir, &["init", "What?"]).trim().to_owned();
    let p = project.as_str();
    assert!(ok(&dir, &["prompt", p]).contains("Question: What?"));
    let agents = ["claude", "codex", "antigravity"];
    for (number, agent) in agents.iter().enumerate() {
        fs::write(dir.join("in.md"), format!("Finding {number}")).unwrap();
        ok(&dir, &["submit", p, agent, "in.md"]);
    }
    for agent in agents {
        for (number, alias) in aliases(&ok(&dir, &["review-packet", p, agent]))
            .iter()
            .enumerate()
        {
            fs::write(dir.join("in.md"), format!("Review {number}")).unwrap();
            ok(&dir, &["review", p, agent, alias, "in.md"]);
        }
    }
    assert_eq!(ok(&dir, &["status", p]), "Drafts: 3/3 | Reviews: 6/6\n");
    assert!(ok(&dir, &["synthesis-packet", p]).contains("Finding 2"));
    ok(&dir, &["verify", p]);
    ok(&dir, &["cancel", p]);
    let (success, _, stderr) = cli(&dir, &["submit", p, "claude", "in.md"]);
    assert!(!success && stderr.contains("cancelled"), "{stderr}");
}

#[test]
fn bad_input_files() {
    let dir = workspace();
    let project = ok(&dir, &["init", "What?"]).trim().to_owned();
    let p = project.as_str();
    fs::write(dir.join("big.md"), "x".repeat(1_048_577)).unwrap();
    fs::write(dir.join("binary.md"), [0xff, 0xfe, 0x00]).unwrap();
    for (file, message) in [("big.md", "larger than"), ("binary.md", "UTF-8")] {
        let (success, _, stderr) = cli(&dir, &["submit", p, "claude", file]);
        assert!(!success && stderr.contains(message), "{stderr}");
    }
    assert_eq!(ok(&dir, &["status", p]), "Drafts: 0/3 | Reviews: 0/6\n");
}

#[test]
fn fake_run() {
    let dir = workspace();
    let real = ok(&dir, &["init", "What?"]).trim().to_owned();
    let (success, _, stderr) = cli(&dir, &["run", &real]);
    assert!(!success && stderr.contains("--fake"), "{stderr}");
    let fake = ok(&dir, &["init", "--fake", "What?"]).trim().to_owned();
    assert_eq!(ok(&dir, &["run", &fake]), "Jobs: 9 succeeded, 0 failed\n");
    ok(&dir, &["verify", &fake]);
}

#[cfg(target_os = "linux")]
fn doctor(lab: &support::Lab, proxy: Option<&str>) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_open-colloquium"));
    command
        .current_dir(&lab.root)
        .arg("doctor")
        .env("PATH", lab.path())
        .env("HOME", &lab.root)
        .env("XDG_CONFIG_HOME", lab.root.join("config"));
    if let Some(name) = proxy {
        command.env(name, "http://proxy.invalid:3128");
    }
    let output = command.output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_lists_all_three() {
    let lab = support::Lab::new();
    lab.install("claude", &support::CLAUDE_OK);
    lab.install("codex", &support::CODEX_OK);
    let output = doctor(&lab, None);
    for agent in ["claude", "codex", "antigravity"] {
        assert!(output.contains(&format!("\n{agent}\n")), "{output}");
    }
    assert!(output.contains("disabled"));
    assert!(!output.contains("owner@example.com"));
    assert!(!lab.root.join(".council").exists());
    if open_colloquium::adapters::sandbox::supported().is_ok() {
        assert_eq!(output.matches("status: ready").count(), 2, "{output}");
        assert!(output.contains("version: 2.1.358 (verified)"), "{output}");
    } else {
        assert!(!output.contains("ready"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_prints_no_control_characters() {
    let mut lab = support::Lab::new();
    let plain = lab.root.clone();
    lab.root = plain.join("a\u{1b}[2J\nstatus fake\u{202e}");
    support::private_dir(&lab.root);
    support::private_dir(&lab.path());
    lab.install("claude", &support::CLAUDE_OK);
    let output = doctor(&lab, None);
    lab.root = plain;
    assert!(!output.contains(['\u{1b}', '\u{202e}']), "{output:?}");
    assert!(!output.lines().any(|line| line.starts_with("status fake")));
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_reports_an_upstream_proxy() {
    let lab = support::Lab::new();
    lab.install("claude", &support::CLAUDE_OK);
    for name in support::PROXY_VARIABLES {
        let output = doctor(&lab, Some(name));
        assert!(output.contains(&format!("{name} is set")), "{output}");
        assert!(!output.contains("ready") && !output.contains("proxy.invalid"));
    }
}
