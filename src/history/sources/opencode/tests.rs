use super::db::tests::create;
use super::*;
use crate::history::actions::Target;
use crate::history::model::{EventKind, Message, Part, Relationship, Role, Visibility};
use crate::history::sources::Registry;

const ROOT: &str = "ses_root";
const CHILD: &str = "ses_child";

/// A database with a root session, whose assistant content is inline in one
/// record and in `session_part` rows in the other, and a subagent of it.
fn fixture(dir: &Path) -> PathBuf {
    let db = dir.join("opencode.db");
    create(
        &db,
        &[
            (
                ROOT,
                None,
                "/work/walrus",
                Some("Feeding plan"),
                1_790_000_000_000,
            ),
            (CHILD, Some(ROOT), "/work/walrus", None, 1_790_000_000_500),
        ],
        &[
            (ROOT, "system", 1, 1_000, r#"{"text":"tools changed"}"#, &[]),
            (
                ROOT,
                "user",
                2,
                2_000,
                r#"{"text":"is the walrus fed?"}"#,
                &[],
            ),
            (
                ROOT,
                "assistant",
                3,
                3_000,
                r#"{"model":{"id":"deepseek-flash"},"tokens":{"input":5,"output":2,"reasoning":1,"cache":{"read":7,"write":0}},
                   "content":[{"type":"reasoning","text":"check the log"},
                              {"type":"tool","id":"call_1","name":"shell","state":{"status":"completed",
                               "input":{"command":"cat feed.log"},"content":[{"type":"text","text":"fed at noon"}]}},
                              {"type":"text","text":"Yes, at noon."}]}"#,
                &[],
            ),
            (ROOT, "idle", 4, 3_500, r#"{"outcome":"succeeded"}"#, &[]),
            (
                ROOT,
                "assistant",
                5,
                4_000,
                r#"{"model":{"id":"deepseek-pro"},"content":[]}"#,
                &[
                    r#"{"type":"text","text":"Herring tomorrow."}"#,
                    r#"{"type":"tool","id":"call_2","name":"read","state":{"status":"error","input":{},"error":{"message":"no such file"}}}"#,
                ],
            ),
            (
                ROOT,
                "compaction",
                6,
                5_000,
                r#"{"summary":"walrus feeding summary"}"#,
                &[],
            ),
            (ROOT, "user", 7, 6_000, "not json", &[]),
            (
                CHILD,
                "user",
                1,
                1_500,
                r#"{"text":"find the feed log"}"#,
                &[],
            ),
        ],
    );
    db
}

fn far_future() -> SystemTime {
    SystemTime::now() + Duration::from_secs(3600)
}

fn messages(transcript: &Transcript) -> Vec<(Visibility, &Message)> {
    transcript
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Message(message) => Some((event.visibility, message)),
            _ => None,
        })
        .collect()
}

#[test]
fn sessions_list_with_virtual_paths_and_subagents_as_children() {
    let dir = tempfile::tempdir().unwrap();
    let db = fixture(dir.path());
    let adapter = OpenCodeAdapter::new(db.clone());
    let discovery = adapter.discover(far_future());
    assert_eq!(discovery.completeness, Completeness::Complete);
    let mut found: Vec<_> = discovery
        .found
        .iter()
        .map(|located| {
            (
                located.key.native_id.as_str(),
                located.path.clone(),
                located.size,
            )
        })
        .collect();
    found.sort();
    assert_eq!(
        found,
        [(CHILD, db.join(CHILD), 1), (ROOT, db.join(ROOT), 7)]
    );

    let registry = Registry::default().with_opencode(Some(db.clone()));
    let key = registry.key_of(&db.join(ROOT)).unwrap();
    assert_eq!(
        (key.instance.kind, key.native_id.as_str()),
        (SourceKind::OpenCode, ROOT)
    );

    let child = adapter
        .decode(&adapter.resolve(CHILD, far_future()).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        child.relationship,
        Relationship::Child {
            parent: ROOT.to_owned()
        }
    );
}

#[test]
fn records_decode_to_dialogue_reasoning_and_tool_calls() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = OpenCodeAdapter::new(fixture(dir.path()));
    let located = adapter.resolve(ROOT, far_future()).unwrap();
    let transcript = adapter.decode(&located).unwrap().unwrap();
    assert_eq!(transcript.path(), located.path);
    assert_eq!(transcript.meta.summary.as_deref(), Some("Feeding plan"));
    assert_eq!(transcript.meta.cwd, Some(PathBuf::from("/work/walrus")));
    assert_eq!(transcript.meta.model.as_deref(), Some("deepseek-pro"));
    assert_eq!(transcript.relationship, Relationship::Root);
    assert_eq!(transcript.diagnostics.len(), 1);

    let shown: Vec<(Visibility, Role, &[Part])> = messages(&transcript)
        .into_iter()
        .map(|(visibility, message)| (visibility, message.role, message.parts.as_slice()))
        .collect();
    let text = |text: &str| Part::Text(text.to_owned());
    let result = |call: &str, output: serde_json::Value| Part::ToolResult {
        call_id: call.to_owned(),
        output: Some(output),
    };
    assert_eq!(
        shown,
        [
            (
                Visibility::Injected,
                Role::User,
                &[text("tools changed")][..]
            ),
            (
                Visibility::Dialogue,
                Role::User,
                &[text("is the walrus fed?")][..]
            ),
            (
                Visibility::Dialogue,
                Role::Assistant,
                &[
                    Part::Thinking("check the log".to_owned()),
                    Part::ToolCall {
                        id: "call_1".to_owned(),
                        name: "shell".to_owned(),
                        input: serde_json::json!({"command": "cat feed.log"}),
                    },
                ][..]
            ),
            (
                Visibility::Dialogue,
                Role::User,
                &[result(
                    "call_1",
                    serde_json::json!([{"type": "text", "text": "fed at noon"}])
                )][..]
            ),
            (
                Visibility::Dialogue,
                Role::Assistant,
                &[text("Yes, at noon.")][..]
            ),
            (
                Visibility::Dialogue,
                Role::Assistant,
                &[
                    text("Herring tomorrow."),
                    Part::ToolCall {
                        id: "call_2".to_owned(),
                        name: "read".to_owned(),
                        input: serde_json::json!({}),
                    },
                ][..]
            ),
            (
                Visibility::Dialogue,
                Role::User,
                &[result("call_2", serde_json::json!("no such file"))][..]
            ),
        ]
    );
    let usage = messages(&transcript)[2].1.usage.unwrap();
    assert_eq!((usage.input, usage.output, usage.cache_read), (5, 3, 7));
    assert!(transcript.events.iter().any(|event| matches!(
        &event.kind,
        EventKind::Note { text, searchable: true, .. } if text == "walrus feeding summary"
    )));
}

#[test]
fn sessions_resume_by_id_in_their_directory() {
    let adapter = OpenCodeAdapter::new(PathBuf::from("/nonexistent/opencode.db"));
    let project = tempfile::tempdir().unwrap();
    let path = adapter.db().join(ROOT);
    let target = Target {
        path: &path,
        project: Some(project.path()),
    };
    let launch = Launch {
        launcher: Launcher::default_for(SourceKind::OpenCode),
        default_args: Vec::new(),
    };
    let resume = adapter.resume(target, false, &launch).unwrap();
    assert_eq!(resume.command.get_program(), "opencode");
    let args: Vec<_> = resume.command.get_args().collect();
    assert_eq!(args, ["-s", ROOT]);
    assert_eq!(resume.command.get_current_dir(), Some(project.path()));
    assert!(adapter.resume(target, true, &launch).is_err());
    assert!(adapter.discover(far_future()).found.is_empty());
}
