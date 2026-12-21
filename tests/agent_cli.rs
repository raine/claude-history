use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_claude-history"))
}

/// The binary with `HOME` at `home`, so its caches and the Codex home and
/// OpenCode database it reads stay out of the user's.
fn command(home: &Path) -> Command {
    let mut command = Command::new(binary());
    command
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("CODEX_SQLITE_HOME")
        .env_remove("XDG_DATA_HOME");
    command
}

fn run(config: &Path, args: &[&str]) -> Output {
    command(&config.join("home"))
        .env("CLAUDE_CONFIG_DIR", config)
        .env(
            "PI_CODING_AGENT_SESSION_DIR",
            config.join("empty-agent-sessions"),
        )
        .args(args)
        .output()
        .expect("run claude-history")
}

fn run_pi(config: &Path, sessions: &Path, args: &[&str]) -> Output {
    command(&config.join("home"))
        .env("CLAUDE_CONFIG_DIR", config)
        .env("PI_CODING_AGENT_SESSION_DIR", sessions)
        .args(args)
        .output()
        .expect("run claude-history with Pi sessions")
}

fn project(config: &Path) -> PathBuf {
    let project = config.join("projects").join("-tmp-agent-phase3-tests");
    std::fs::create_dir_all(&project).expect("create project");
    project
}

fn write_transcript(path: &Path, needle: &str) {
    write_transcript_at(path, needle, "2026-07-20");
}

/// Backdate a transcript's modification time.
///
/// Conversation timestamps come from the file's mtime (see
/// `history::parser`), not from the records inside it, so time filtering can
/// only be exercised by changing the mtime. `stamp` is `YYYYMMDDhhmm`.
fn set_modified(path: &Path, stamp: &str) {
    let status = Command::new("touch")
        .args(["-t", stamp])
        .arg(path)
        .status()
        .expect("run touch");
    assert!(status.success(), "touch -t {stamp} failed");
}

fn write_transcript_at(path: &Path, needle: &str, date: &str) {
    let user = serde_json::json!({
        "type": "user",
        "timestamp": format!("{date}T00:00:00Z"),
        "cwd": "/tmp/agent-phase3-tests",
        "message": {"role": "user", "content": needle}
    });
    let assistant = serde_json::json!({
        "type": "assistant",
        "timestamp": format!("{date}T00:00:01Z"),
        "message": {"role": "assistant", "content": [{"type": "text", "text": "answer"}]}
    });
    std::fs::write(path, format!("{user}\n{assistant}\n")).expect("write transcript");
}

fn first_ref(output: &[u8]) -> String {
    String::from_utf8_lossy(output)
        .split_whitespace()
        .find_map(|field| field.strip_prefix("ref="))
        .expect("search ref")
        .trim_end_matches(|character: char| !character.is_ascii_hexdigit())
        .to_string()
}

#[test]
fn pi_sessions_support_agent_search_read_and_outline_without_claude_storage() {
    let config = tempfile::tempdir().expect("config");
    let sessions = tempfile::tempdir().expect("sessions");
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pi/v3-branched.jsonl"),
        sessions.path().join("pi.jsonl"),
    )
    .expect("copy Pi fixture");

    let search = run_pi(
        config.path(),
        sessions.path(),
        &["agent", "search", "--lexical", "active root question"],
    );
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    let search_text = String::from_utf8_lossy(&search.stdout);
    assert!(search_text.contains("uuid=01912345-6789-7abc-8def-0123456789ab"));
    assert!(!search_text.contains("ABANDONED_BRANCH_SENTINEL"));
    let reference = first_ref(&search.stdout);

    let read = run_pi(
        config.path(),
        sessions.path(),
        &["agent", "read", &reference],
    );
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let read_text = String::from_utf8_lossy(&read.stdout);
    assert!(read_text.contains("active root question"));
    assert!(!read_text.contains("compaction summary searchable"));
    assert!(!read_text.contains("branch summary searchable"));
    assert!(!read_text.contains("ABANDONED_BRANCH_SENTINEL"));

    let outline = run_pi(
        config.path(),
        sessions.path(),
        &["agent", "outline", &reference],
    );
    assert!(
        outline.status.success(),
        "{}",
        String::from_utf8_lossy(&outline.stderr)
    );
    assert!(String::from_utf8_lossy(&outline.stdout).contains("active root question"));
}

#[test]
fn omp_sessions_support_agent_search_and_direct_render() {
    let config = tempfile::tempdir().expect("config");
    let sessions = tempfile::tempdir().expect("sessions");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/omp/v3.jsonl");
    std::fs::copy(&fixture, sessions.path().join("omp.jsonl")).expect("copy OMP fixture");

    let search = run_pi(
        config.path(),
        sessions.path(),
        &["agent", "search", "--lexical", "OMP active question"],
    );
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    let search_text = String::from_utf8_lossy(&search.stdout);
    assert!(search_text.contains("uuid=omp_session_custom_id"));
    assert!(!search_text.contains("OMP_ABANDONED_SENTINEL"));
    let reference = first_ref(&search.stdout);

    let read = run_pi(
        config.path(),
        sessions.path(),
        &["agent", "read", &reference],
    );
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert!(String::from_utf8_lossy(&read.stdout).contains("OMP active answer"));

    let rendered = command(&config.path().join("home"))
        .args(["--no-color", "--render"])
        .arg(fixture)
        .output()
        .expect("render OMP fixture");
    assert!(rendered.status.success());
    let rendered = String::from_utf8_lossy(&rendered.stdout);
    assert!(rendered.contains("OMP"));
    assert!(rendered.contains("OMP active question"));
    assert!(!rendered.contains("OMP_ABANDONED_SENTINEL"));
    assert!(!rendered.contains("Mode change"));
}

#[test]
fn direct_render_supports_pi_active_branch() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pi/v3-branched.jsonl");
    let home = tempfile::tempdir().expect("home");
    let output = command(home.path())
        .args(["--no-color", "--render"])
        .arg(path)
        .output()
        .expect("render Pi fixture");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rendered = String::from_utf8_lossy(&output.stdout);
    assert!(rendered.contains("Pi"));
    assert!(rendered.contains("active root question"));
    for metadata in [
        "Branch summary",
        "Compaction",
        "Thinking level",
        "Model",
        "Label",
    ] {
        assert!(!rendered.contains(metadata));
    }
    assert!(!rendered.contains("ABANDONED_BRANCH_SENTINEL"));
}

#[test]
fn malformed_and_missing_refs_have_structured_stderr_and_nonzero_exit() {
    let config = tempfile::tempdir().expect("config");
    project(config.path());

    let invalid = run(config.path(), &["agent", "read", "not-a-ref"]);
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&invalid.stderr)
            .starts_with("protocol agent-error kind=invalid-ref ref=not-a-ref")
    );

    let missing = run(config.path(), &["agent", "read", "ch_12345678"]);
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .starts_with("protocol agent-error kind=not-found ref=ch_12345678")
    );
}

#[test]
fn target_transcript_and_range_failures_have_precise_kinds() {
    let config = tempfile::tempdir().expect("config");
    let transcript = project(config.path()).join("12345678-1234-4234-9234-123456789abc.jsonl");
    write_transcript(&transcript, "phase three needle");

    let search = run(
        config.path(),
        &["agent", "search", "--lexical", "phase three needle"],
    );
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    let reference = first_ref(&search.stdout);

    let range = run(
        config.path(),
        &["agent", "read", &format!("{reference}:m99")],
    );
    assert!(!range.status.success());
    assert!(String::from_utf8_lossy(&range.stderr).starts_with(&format!(
        "protocol agent-error kind=out-of-range ref={reference}"
    )));

    std::fs::write(&transcript, "{malformed\n").expect("malform transcript");
    let malformed = run(config.path(), &["agent", "read", &reference]);
    assert!(!malformed.status.success());
    assert!(
        String::from_utf8_lossy(&malformed.stderr).starts_with(&format!(
            "protocol agent-error kind=malformed-transcript ref={reference}"
        ))
    );
}

#[test]
fn search_reports_partial_warnings_and_preserves_compact_success_output() {
    let config = tempfile::tempdir().expect("config");
    let project = project(config.path());
    write_transcript(
        &project.join("12345678-1234-4234-9234-123456789abc.jsonl"),
        "warning contract needle",
    );
    std::fs::write(
        project.join("87654321-1234-4234-9234-123456789abc.jsonl"),
        "{malformed\n",
    )
    .expect("write malformed transcript");

    let output = run(
        config.path(),
        &["agent", "search", "--lexical", "warning contract needle"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("protocol agent-search mode=lexical"));
    assert!(stdout.contains("protocol agent-warning kind=malformed-transcript ref=ch_"));
    assert!(stdout.contains("read ref=ch_"));
}

#[test]
fn local_search_includes_sessions_that_worked_in_the_workspace() {
    let config = tempfile::tempdir().expect("config");
    let group = config.path().join("work").join("group");
    let repo = group.join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    // The process sees the resolved directory, as the recorded cwd does.
    let group = group.canonicalize().expect("canonical group");
    let repo = repo.canonicalize().expect("canonical repo");
    let project = config.path().join("projects").join(
        group
            .to_string_lossy()
            .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-"),
    );
    std::fs::create_dir_all(&project).expect("create project");
    let write = |name: &str, cwds: &[&Path]| {
        let lines: Vec<String> = cwds
            .iter()
            .map(|cwd| {
                serde_json::json!({
                    "type": "user",
                    "timestamp": "2026-07-20T00:00:00Z",
                    "cwd": cwd,
                    "message": {"role": "user", "content": "scoped cwd needle"}
                })
                .to_string()
            })
            .collect();
        std::fs::write(project.join(name), lines.join("\n") + "\n").expect("write transcript");
    };
    write(
        "12345678-1234-4234-9234-123456789abc.jsonl",
        &[&group, &repo.join("src")],
    );
    write(
        "87654321-1234-4234-9234-123456789abc.jsonl",
        &[&group, &group.join("repo-other")],
    );

    let search = command(&config.path().join("home"))
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env(
            "PI_CODING_AGENT_SESSION_DIR",
            config.path().join("empty-agent-sessions"),
        )
        .current_dir(&repo)
        .args([
            "agent",
            "search",
            "--local",
            "--lexical",
            "scoped cwd needle",
        ])
        .output()
        .expect("run local search");
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    let stdout = String::from_utf8_lossy(&search.stdout);
    assert!(stdout.contains("uuid=12345678-"), "{stdout}");
    assert!(!stdout.contains("uuid=87654321-"), "{stdout}");
    let outline = run(
        config.path(),
        &["agent", "outline", &first_ref(&search.stdout)],
    );
    assert!(
        outline.status.success(),
        "{}",
        String::from_utf8_lossy(&outline.stderr)
    );
    assert!(String::from_utf8_lossy(&outline.stdout).contains("12345678"));
}

#[test]
fn ref_only_commands_parse_only_the_selected_transcript() {
    let config = tempfile::tempdir().expect("config");
    let project = project(config.path());
    let selected = project.join("12345678-1234-4234-9234-123456789abc.jsonl");
    write_transcript(&selected, "selected transcript needle");

    let search = run(
        config.path(),
        &["agent", "search", "--lexical", "selected transcript needle"],
    );
    assert!(search.status.success());
    let reference = first_ref(&search.stdout);
    std::fs::write(
        project.join("87654321-1234-4234-9234-123456789abc.jsonl"),
        "{malformed\n",
    )
    .expect("write unrelated malformed transcript");

    let outline = run(config.path(), &["agent", "outline", &reference]);

    assert!(
        outline.status.success(),
        "{}",
        String::from_utf8_lossy(&outline.stderr)
    );
    assert!(outline.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&outline.stdout);
    assert!(stdout.contains("m1 role=user"));
    assert!(stdout.contains("m2 role=assistant"));
    assert!(!stdout.contains("malformed-transcript"));
}

#[test]
fn selected_partial_transcript_recovers_records_and_reports_warning() {
    let config = tempfile::tempdir().expect("config");
    let transcript = project(config.path()).join("12345678-1234-4234-9234-123456789abc.jsonl");
    write_transcript(&transcript, "partial transcript needle");
    let search = run(
        config.path(),
        &["agent", "search", "--lexical", "partial transcript needle"],
    );
    assert!(search.status.success());
    let reference = first_ref(&search.stdout);
    let content = std::fs::read_to_string(&transcript).expect("read transcript");
    let (first, second) = content.split_once('\n').expect("two records");
    std::fs::write(&transcript, format!("{first}\n{{malformed\n{second}"))
        .expect("write partial transcript");

    let recovered_search = run(
        config.path(),
        &["agent", "search", "--lexical", "partial transcript needle"],
    );
    assert!(recovered_search.status.success());
    let search_stdout = String::from_utf8_lossy(&recovered_search.stdout);
    assert!(search_stdout.contains("focus=m1..m1"));
    assert!(search_stdout.contains("kind=malformed-transcript"));

    let within = run(
        config.path(),
        &[
            "agent",
            "within",
            &reference,
            "partial transcript needle",
            "--lexical",
        ],
    );
    assert!(within.status.success());
    assert!(String::from_utf8_lossy(&within.stdout).contains("focus=m1..m1"));

    let read = run(
        config.path(),
        &["agent", "read", &format!("{reference}:m1")],
    );
    assert!(read.status.success());
    assert!(String::from_utf8_lossy(&read.stdout).contains("partial transcript needle"));

    let outline = run(config.path(), &["agent", "outline", &reference]);

    assert!(outline.status.success());
    let stdout = String::from_utf8_lossy(&outline.stdout);
    assert!(stdout.contains("warnings=1"));
    assert!(stdout.contains("kind=malformed-transcript"));
    assert!(stdout.contains("m1 role=user"));
    assert!(stdout.contains("m2 role=assistant"));

    let bounded = run(
        config.path(),
        &["agent", "read", &reference, "--budget", "180"],
    );
    assert!(bounded.status.success());
    let bounded_stdout = String::from_utf8_lossy(&bounded.stdout);
    assert!(bounded_stdout.chars().count() <= 180);
    assert!(bounded_stdout.contains("warnings=1"));
    assert!(bounded_stdout.contains("continue read"));
    assert_eq!(bounded_stdout.lines().count(), 2);
}

#[test]
fn agent_filesystem_failures_use_io_envelope() {
    let config = tempfile::tempdir().expect("config");
    std::fs::write(config.path().join("projects"), "not a directory").expect("write projects file");

    let output = run(config.path(), &["agent", "search", "--lexical", "needle"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("protocol agent-error kind=io"));
}

#[test]
fn search_time_range_narrows_the_corpus_without_reporting_skips() {
    let config = tempfile::tempdir().expect("config");
    let project = project(config.path());

    let recent = project.join("11111111-1111-4111-9111-111111111111.jsonl");
    let old = project.join("22222222-2222-4222-9222-222222222222.jsonl");
    write_transcript_at(&recent, "time filter needle", "2026-07-20");
    write_transcript_at(&old, "time filter needle", "2020-01-15");
    set_modified(&recent, "202607200000");
    set_modified(&old, "202001150000");

    let unfiltered = run(
        config.path(),
        &["agent", "search", "--lexical", "time filter needle"],
    );
    assert!(
        unfiltered.status.success(),
        "{}",
        String::from_utf8_lossy(&unfiltered.stderr)
    );
    let unfiltered_stdout = String::from_utf8_lossy(&unfiltered.stdout);
    assert!(unfiltered_stdout.contains("uuid=11111111"));
    assert!(unfiltered_stdout.contains("uuid=22222222"));

    let filtered = run(
        config.path(),
        &[
            "agent",
            "search",
            "--lexical",
            "time filter needle",
            "--since",
            "2026-01-01",
        ],
    );
    assert!(
        filtered.status.success(),
        "{}",
        String::from_utf8_lossy(&filtered.stderr)
    );
    let filtered_stdout = String::from_utf8_lossy(&filtered.stdout);
    assert!(filtered_stdout.contains("uuid=11111111"));
    assert!(
        !filtered_stdout.contains("uuid=22222222"),
        "out-of-window conversation still returned: {filtered_stdout}"
    );

    // Key discovery walks the projects directory independently of the time
    // filter, so an unfiltered key list would report every excluded
    // conversation as a skipped transcript and claim partial coverage.
    assert!(
        !filtered_stdout.contains("kind=skipped"),
        "filtered-out conversations were reported as skipped: {filtered_stdout}"
    );

    // The converse: narrowing the key list must not hide diagnostics for files
    // that are inside the window but failed to parse, or a filtered search would
    // claim full coverage it does not have.
    let unparseable = project.join("33333333-3333-4333-9333-333333333333.jsonl");
    std::fs::write(&unparseable, "{malformed\n").expect("write malformed transcript");
    set_modified(&unparseable, "202607200000");

    let with_malformed = run(
        config.path(),
        &[
            "agent",
            "search",
            "--lexical",
            "time filter needle",
            "--since",
            "2026-01-01",
        ],
    );
    assert!(with_malformed.status.success());
    let with_malformed_stdout = String::from_utf8_lossy(&with_malformed.stdout);
    assert!(
        with_malformed_stdout.contains("kind=malformed-transcript"),
        "in-window malformed transcript was silently dropped: {with_malformed_stdout}"
    );
}

#[test]
fn search_rejects_an_inverted_time_range() {
    let config = tempfile::tempdir().expect("config");
    let transcript = project(config.path()).join("33333333-3333-4333-9333-333333333333.jsonl");
    write_transcript(&transcript, "inverted range needle");

    let output = run(
        config.path(),
        &[
            "agent",
            "search",
            "--lexical",
            "inverted range needle",
            "--after",
            "2026-07-20",
            "--before",
            "2026-01-01",
        ],
    );

    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .starts_with("protocol agent-error kind=out-of-range"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn direct_uuid_and_pi_filename_inputs_preserve_agent_recipes() {
    let config = tempfile::tempdir().unwrap();
    let sessions = tempfile::tempdir().unwrap();
    let uuid = "01912345-6789-7abc-8def-0123456789ab";
    let stem = format!("2026-09-08T20-20-22-361Z_{uuid}");
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pi/v3-branched.jsonl"),
        sessions.path().join(format!("{stem}.jsonl")),
    )
    .unwrap();
    std::fs::write(
        config.path().join("settings.json"),
        serde_json::json!({"sessionDir": sessions.path()}).to_string(),
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        let output = command(&config.path().join("home"))
            .env("CLAUDE_CONFIG_DIR", config.path())
            .env("PI_CODING_AGENT_DIR", config.path())
            .env_remove("PI_CODING_AGENT_SESSION_DIR")
            .env_remove("OMP_PROFILE")
            .env_remove("PI_PROFILE")
            .current_dir(config.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    for identity in [uuid.to_owned(), stem.clone(), format!("{stem}.jsonl")] {
        let outline = invoke(&["agent", "outline", &identity]);
        assert!(outline.contains("active root question"));
        let read = invoke(&[
            "agent",
            "read",
            &format!("{identity}:m1..m2"),
            "--focus",
            &format!("{uuid}:m1"),
        ]);
        assert!(read.contains("active root question"));
        assert!(!read.contains("ABANDONED_BRANCH_SENTINEL"));
        let within = invoke(&[
            "agent",
            "within",
            &identity,
            "active root question",
            "--exact",
        ]);
        let handle = first_ref(within.as_bytes());
        let opaque = invoke(&["agent", "outline", &handle]);
        assert_eq!(outline, opaque);
        let anchor = within
            .split_whitespace()
            .find_map(|field| field.strip_prefix("anchors="))
            .unwrap()
            .split(',')
            .next()
            .unwrap();
        let anchored = invoke(&["agent", "read", &identity, "--anchor", anchor]);
        assert!(anchored.contains("active root question"));
    }
}

#[test]
fn duplicate_uuid_cli_errors_offer_resolvable_handles() {
    let config = tempfile::tempdir().unwrap();
    let uuid = "12345678-1234-4234-9234-123456789abc";
    for name in ["-tmp-first", "-tmp-second"] {
        let dir = config.path().join("projects").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        write_transcript(&dir.join(format!("{uuid}.jsonl")), name);
    }
    for args in [
        vec!["agent", "outline", uuid],
        vec!["agent", "read", uuid],
        vec!["agent", "within", uuid, "answer"],
    ] {
        let output = run(config.path(), &args);
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("kind=ambiguous-ref"));
        assert!(error.contains("retry%20with"));
        assert!(error.contains("-tmp-first"));
        assert!(error.contains("-tmp-second"));
    }
    let missing = run(
        config.path(),
        &["agent", "outline", "00000000-0000-0000-0000-000000000000"],
    );
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("kind=not-found"));
}

#[test]
fn uuid_qualified_focus_matches_handle_focus_across_conversations() {
    let config = tempfile::tempdir().unwrap();
    let dir = project(config.path());
    let first = "12345678-1234-4234-9234-123456789abc";
    let second = "87654321-1234-4234-9234-123456789abc";
    for uuid in [first, second] {
        write_transcript(
            &dir.join(format!("{uuid}.jsonl")),
            &"bounded evidence ".repeat(100),
        );
    }
    let outline = run(config.path(), &["agent", "outline", second]);
    assert!(outline.status.success());
    let handle = first_ref(&outline.stdout);
    let mut results = Vec::new();
    for focus in [format!("{second}:m1"), format!("{handle}:m1")] {
        let output = run(
            config.path(),
            &[
                "agent", "read", first, second, "--focus", &focus, "--budget", "1200",
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        results.push(output.stdout);
    }
    assert_eq!(results[0], results[1]);
}

#[test]
fn lexical_and_exact_search_omit_semantic_breakdowns() {
    let config = tempfile::tempdir().expect("config");
    write_transcript(
        &project(config.path()).join("12345678-1234-4234-9234-123456789abc.jsonl"),
        "cache warming",
    );
    for mode in ["lexical", "exact"] {
        let output = run(
            config.path(),
            &["agent", "search", "--mode", mode, "cache warming"],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("hit project="));
        for atom in [" hybrid=", " semantic=", " lexical="] {
            assert!(!text.contains(atom), "{text}");
        }
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create directory");
    for entry in std::fs::read_dir(from).expect("list directory") {
        let path = entry.expect("directory entry").path();
        let target = to.join(path.file_name().expect("file name"));
        if path.is_dir() {
            copy_dir(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("copy file");
        }
    }
}

#[test]
fn codex_threads_support_agent_search_read_and_outline() {
    const FORK: &str = "01a00000-0000-7000-8000-000000000003";
    const EXEC: &str = "01a00000-0000-7000-8000-000000000006";
    let config = tempfile::tempdir().expect("config");
    let codex = tempfile::tempdir().expect("codex home");
    copy_dir(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex"),
        codex.path(),
    );
    let run_codex = |args: &[&str]| {
        command(&config.path().join("home"))
            .env("CLAUDE_CONFIG_DIR", config.path())
            .env(
                "PI_CODING_AGENT_SESSION_DIR",
                config.path().join("empty-agent-sessions"),
            )
            .env("CODEX_HOME", codex.path())
            .args(args)
            .output()
            .expect("run claude-history with a Codex home")
    };

    let search = run_codex(&["agent", "search", "--lexical", "ocelot example"]);
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    let search_text = String::from_utf8_lossy(&search.stdout);
    assert!(
        search_text.contains(&format!("uuid={FORK}")),
        "{search_text}"
    );
    let reference = first_ref(&search.stdout);

    let read = run_codex(&["agent", "read", &reference]);
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let read_text = String::from_utf8_lossy(&read.stdout);
    assert!(
        read_text.contains("Here is an ocelot example."),
        "{read_text}"
    );
    // The history the fork continues from is the base thread's own.
    assert!(!read_text.contains("walrus"), "{read_text}");

    let outline = run_codex(&["agent", "outline", &reference]);
    assert!(
        outline.status.success(),
        "{}",
        String::from_utf8_lossy(&outline.stderr)
    );
    assert!(String::from_utf8_lossy(&outline.stdout).contains("ocelot"));

    // exec runs stay out of agent search like they stay out of the list.
    let hidden = run_codex(&["agent", "search", "--lexical", "iguana report"]);
    assert!(hidden.status.success());
    assert!(!String::from_utf8_lossy(&hidden.stdout).contains(EXEC));

    // --all-kinds searches them, and their refs resolve without it.
    let all = run_codex(&[
        "agent",
        "search",
        "--lexical",
        "--all-kinds",
        "iguana report",
    ]);
    assert!(
        all.status.success(),
        "{}",
        String::from_utf8_lossy(&all.stderr)
    );
    assert!(String::from_utf8_lossy(&all.stdout).contains(&format!("uuid={EXEC}")));
    let exec_ref = first_ref(&all.stdout);
    let exec_outline = run_codex(&["agent", "outline", &exec_ref]);
    assert!(
        exec_outline.status.success(),
        "{}",
        String::from_utf8_lossy(&exec_outline.stderr)
    );
    assert!(String::from_utf8_lossy(&exec_outline.stdout).contains(&format!("uuid={EXEC}")));
}

fn write_tui_config(config: &Path, body: &str) -> PathBuf {
    let file = config.join("home/.config/claude-history/config.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, body).unwrap();
    file
}

#[test]
fn shared_exclude_paths_filters_search_without_skips_and_preserves_explicit_access() {
    let config = tempfile::tempdir().unwrap();
    let project = project(config.path());
    let hidden_id = "11111111-1111-4111-8111-111111111111";
    let visible_id = "22222222-2222-4222-8222-222222222222";
    let missing_id = "33333333-3333-4333-8333-333333333333";
    let hidden = project.join(format!("{hidden_id}.jsonl"));
    let visible = project.join(format!("{visible_id}.jsonl"));
    let missing = project.join(format!("{missing_id}.jsonl"));
    for path in [&hidden, &visible, &missing] {
        write_transcript(path, "path exclusion needle");
    }
    let text = std::fs::read_to_string(&visible).unwrap();
    std::fs::write(
        &visible,
        text.replace("/tmp/agent-phase3-tests", "/work/real-project"),
    )
    .unwrap();
    let text = std::fs::read_to_string(&missing).unwrap();
    std::fs::write(
        &missing,
        text.replace(r#""cwd":"/tmp/agent-phase3-tests","#, ""),
    )
    .unwrap();
    let unfiltered = run(
        config.path(),
        &["agent", "within", hidden_id, "needle", "--lexical"],
    );
    assert!(unfiltered.status.success());
    let reference = first_ref(&unfiltered.stdout);
    let config_file = write_tui_config(
        config.path(),
        "[tui]\nexclude_paths = [\"/tmp/\", \"/private/tmp/\"]\n",
    );

    // Repeated invocations exercise both a freshly published and an
    // unchanged store generation.
    for mode in ["--lexical", "--exact", "--lexical"] {
        let output = run(
            config.path(),
            &["agent", "search", mode, "path exclusion needle"],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(!text.contains(hidden_id), "{text}");
        assert!(text.contains(visible_id), "{text}");
        assert!(text.contains(missing_id), "{text}");
        assert!(!text.contains("kind=skipped"), "{text}");
    }
    for args in [
        vec!["agent", "read", reference.as_str()],
        vec!["agent", "outline", hidden_id],
        vec!["agent", "within", hidden_id, "needle", "--lexical"],
    ] {
        let output = run(config.path(), &args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("path exclusion needle"));
    }
    let render = run(
        config.path(),
        &[
            "--no-color",
            "--no-pager",
            "--render",
            hidden.to_str().unwrap(),
        ],
    );
    assert!(render.status.success());
    assert!(String::from_utf8_lossy(&render.stdout).contains("path exclusion needle"));
    assert!(hidden.exists());

    std::fs::write(
        project.join("44444444-4444-4444-8444-444444444444.jsonl"),
        "{malformed\n",
    )
    .unwrap();
    let output = run(config.path(), &["agent", "search", "--lexical", "needle"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("kind=malformed-transcript"), "{text}");
    std::fs::remove_file(config_file).unwrap();
    let restored = run(config.path(), &["agent", "search", "--lexical", "needle"]);
    assert!(restored.status.success());
    assert!(String::from_utf8_lossy(&restored.stdout).contains(hidden_id));
}

#[test]
fn shared_exclude_paths_filters_pi_and_omp_header_cwd() {
    for (fixture, uuid, query) in [
        (
            "pi/v3-branched.jsonl",
            "01912345-6789-7abc-8def-0123456789ab",
            "active root question",
        ),
        (
            "omp/v3.jsonl",
            "omp_session_custom_id",
            "OMP active question",
        ),
    ] {
        let config = tempfile::tempdir().unwrap();
        let sessions = tempfile::tempdir().unwrap();
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(fixture),
            sessions.path().join("session.jsonl"),
        )
        .unwrap();
        let config_file = write_tui_config(config.path(), "[tui]\nexclude_paths = [\"/tmp/\"]\n");
        for _ in 0..2 {
            let output = run_pi(
                config.path(),
                sessions.path(),
                &["agent", "search", "--lexical", query],
            );
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(!text.contains(uuid), "{text}");
            assert!(!text.contains("kind=skipped"), "{text}");
        }
        std::fs::remove_file(&config_file).unwrap();
        let restored = run_pi(
            config.path(),
            sessions.path(),
            &["agent", "search", "--lexical", query],
        );
        assert!(restored.status.success());
        assert!(String::from_utf8_lossy(&restored.stdout).contains(uuid));
        let reference = first_ref(&restored.stdout);
        write_tui_config(config.path(), "[tui]\nexclude_paths = [\"/tmp/\"]\n");
        let direct = run_pi(
            config.path(),
            sessions.path(),
            &["agent", "outline", &reference],
        );
        assert!(
            direct.status.success(),
            "{}",
            String::from_utf8_lossy(&direct.stderr)
        );
        assert!(String::from_utf8_lossy(&direct.stdout).contains(query));
    }
}

#[test]
fn shared_exclude_paths_filters_codex_threads() {
    const FORK: &str = "01a00000-0000-7000-8000-000000000003";
    let config = tempfile::tempdir().expect("config");
    let codex = tempfile::tempdir().expect("codex home");
    copy_dir(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex"),
        codex.path(),
    );
    let run_codex = |args: &[&str]| {
        command(&config.path().join("home"))
            .env("CLAUDE_CONFIG_DIR", config.path())
            .env(
                "PI_CODING_AGENT_SESSION_DIR",
                config.path().join("empty-agent-sessions"),
            )
            .env("CODEX_HOME", codex.path())
            .args(args)
            .output()
            .expect("run claude-history with a Codex home")
    };
    let claude_id = "11111111-1111-4111-8111-111111111111";
    write_transcript(
        &project(config.path()).join(format!("{claude_id}.jsonl")),
        "ocelot example",
    );
    let search = run_codex(&["agent", "search", "--lexical", "ocelot example"]);
    assert!(String::from_utf8_lossy(&search.stdout).contains(&format!("uuid={FORK}")));
    let reference = first_ref(&search.stdout);

    // The fixture threads all run in /work/demo.
    write_tui_config(config.path(), "[tui]\nexclude_paths = [\"/work/\"]\n");
    let hidden = run_codex(&["agent", "search", "--lexical", "ocelot example"]);
    assert!(
        hidden.status.success(),
        "{}",
        String::from_utf8_lossy(&hidden.stderr)
    );
    let text = String::from_utf8_lossy(&hidden.stdout);
    assert!(!text.contains(FORK), "{text}");
    assert!(text.contains(claude_id), "{text}");
    assert!(!text.contains("kind=skipped"), "{text}");
    let read = run_codex(&["agent", "read", &reference]);
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert!(String::from_utf8_lossy(&read.stdout).contains("ocelot example"));
}
