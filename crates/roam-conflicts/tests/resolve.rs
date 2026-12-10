//! End-to-end tests of the resolver and the record store, on temp dirs.

use roam_conflicts::{
    Action, DiffOutput, Env, Error, GitRunner, How, Kind, Outcome, Request, Resolution, Side,
    State, Store, Take, TranscriptHint, notification, resolve, resolve_all,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DESKTOP: &str = "P56IOI7";
const LAPTOP: &str = "MFZWI3D";
const STAMP: &str = "sync-conflict-20261203-101500";

fn machine_of(device: &str) -> Option<String> {
    match device {
        DESKTOP => Some("desktop".to_string()),
        LAPTOP => Some("laptop".to_string()),
        _ => None,
    }
}

/// A sync root `acme` and a store, in one temp dir. This machine is the
/// laptop.
struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: Store,
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("src/acme");
        fs::create_dir_all(&root).unwrap();
        World {
            store: Store::at(base.join("roam/conflicts")),
            root,
            _tmp: tmp,
        }
    }

    fn write(&self, rel: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.root.join(rel)).unwrap()
    }

    fn request<'a>(&'a self, conflict: &'a Path, hint: TranscriptHint) -> Request<'a> {
        Request {
            conflict,
            sync_root: &self.root,
            hint,
            local_machine: "laptop",
            loser_machine: None,
            label: None,
        }
    }

    fn env<'a>(&'a self, git: Option<&'a dyn GitRunner>) -> Env<'a> {
        Env {
            store: &self.store,
            machine_of: &machine_of,
            git,
        }
    }

    fn resolve(&self, conflict: &Path, hint: TranscriptHint) -> Outcome {
        resolve(&self.request(conflict, hint), &self.env(None)).unwrap()
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    out
}

// ---------------------------------------------------------------- generic

#[test]
fn anything_else_newest_wins_other_saved() {
    let w = World::new();
    let notes = w.write("docs/NOTES.md", "# Notes\ndesktop's line\n");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o644)).unwrap();
    let conflict = w.write(
        &format!("docs/NOTES.{STAMP}-{DESKTOP}.md"),
        "# Notes\nlaptop's line\n",
    );
    fs::set_permissions(&conflict, fs::Permissions::from_mode(0o644)).unwrap();

    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(outcome.kind, Kind::Other);
    assert_eq!(outcome.action, Action::Saved);
    assert!(outcome.notify);
    assert_eq!(outcome.index_needs_refresh, None);
    assert_eq!(
        outcome.line(),
        "acme/docs/NOTES.md (desktop's newer kept, yours saved)"
    );
    assert_eq!(
        notification(std::slice::from_ref(&outcome)).unwrap(),
        "1 conflict: acme/docs/NOTES.md (desktop's newer kept, yours saved)"
    );

    // The newest stays, the other left the sync folder for the store.
    assert_eq!(w.read("docs/NOTES.md"), "# Notes\ndesktop's line\n");
    assert!(!conflict.exists());
    let record = outcome.record.clone().unwrap();
    assert_eq!(record.id, 1);
    assert_eq!(record.path, "docs/NOTES.md");
    assert_eq!(record.current, notes);
    assert_eq!(record.resolution, Resolution::NewestKept);
    assert_eq!(record.state, State::Open);
    assert_eq!(record.conflict_stamp, "20261203-101500");
    assert_eq!(
        (
            record.current_from.side,
            record.current_from.machine.as_deref()
        ),
        (Side::Theirs, Some("desktop"))
    );
    assert_eq!(record.current_from.device.as_deref(), Some(DESKTOP));
    assert_eq!(
        (record.saved_from.side, record.saved_from.machine.as_deref()),
        (Side::Mine, Some("laptop"))
    );
    let saved = record.saved.clone().unwrap();
    assert_eq!(
        saved,
        w.store
            .dir()
            .join(format!("2026-12-03/acme/docs/NOTES.{STAMP}-{DESKTOP}.md"))
    );
    assert_eq!(
        fs::read_to_string(&saved).unwrap(),
        "# Notes\nlaptop's line\n"
    );

    // Only the user can read any of it.
    assert_eq!(mode(&saved), 0o600);
    assert_eq!(mode(&w.store.dir().join("index.json")), 0o600);
    for dir in ["", "2026-12-03", "2026-12-03/acme", "2026-12-03/acme/docs"] {
        assert_eq!(mode(&w.store.dir().join(dir)), 0o700, "{dir}");
    }
    assert_eq!(w.store.list().unwrap(), vec![record.clone()]);
    assert_eq!(w.store.pending().unwrap().len(), 1);

    // Repeating changes nothing and reports the same record.
    let again = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(again.action, Action::AlreadyGone);
    assert!(!again.notify);
    assert_eq!(again.record, Some(record));
    assert_eq!(again.line(), outcome.line());
    assert_eq!(w.store.list().unwrap().len(), 1);
}

#[test]
fn list_diff_take_done() {
    let w = World::new();
    let notes = w.write("NOTES.md", "one\ntwo\nthree\n");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o640)).unwrap();
    let conflict = w.write(&format!("NOTES.{STAMP}-{DESKTOP}.md"), "one\nTWO\nthree\n");
    let id = w
        .resolve(&conflict, TranscriptHint::None)
        .record
        .unwrap()
        .id;
    let saved = w.store.get(id).unwrap().saved.unwrap();

    assert_eq!(
        w.store.diff(id).unwrap(),
        DiffOutput::Text(
            "--- acme/NOTES.md (saved, yours)\n+++ acme/NOTES.md (current, desktop's)\n@@ -1,3 +1,3 @@\n one\n-TWO\n+two\n three\n"
                .to_string()
        )
    );

    // --mine: my version goes back in place, theirs becomes the saved one.
    let taken = w.store.take(id, Take::Mine).unwrap();
    assert_eq!(w.read("NOTES.md"), "one\nTWO\nthree\n");
    assert_eq!(fs::read_to_string(&saved).unwrap(), "one\ntwo\nthree\n");
    assert_eq!((mode(&notes), mode(&saved)), (0o640, 0o600));
    assert_eq!(taken.state, State::Resolved(How::Mine));
    assert!(taken.resolved_at.is_some());
    assert_eq!(
        (taken.current_from.side, taken.saved_from.side),
        (Side::Mine, Side::Theirs)
    );
    assert_eq!(taken.saved_from.machine.as_deref(), Some("desktop"));
    assert!(w.store.pending().unwrap().is_empty());
    // Nothing else appeared next to either file.
    assert_eq!(files_under(&w.root), vec![notes.clone()]);
    assert_eq!(
        files_under(w.store.dir()).len(),
        3,
        "index, lock, one saved copy"
    );

    // Again: already in place, nothing moves.
    w.store.take(id, Take::Mine).unwrap();
    assert_eq!(w.read("NOTES.md"), "one\nTWO\nthree\n");
    // --theirs swaps back; the diff follows.
    let back = w.store.take(id, Take::Theirs).unwrap();
    assert_eq!(w.read("NOTES.md"), "one\ntwo\nthree\n");
    assert_eq!(fs::read_to_string(&saved).unwrap(), "one\nTWO\nthree\n");
    assert_eq!(back.state, State::Resolved(How::Theirs));
    w.store.take(id, Take::Current).unwrap();
    assert_eq!(w.read("NOTES.md"), "one\ntwo\nthree\n");
    w.store.take(id, Take::Saved).unwrap();
    assert_eq!(w.read("NOTES.md"), "one\nTWO\nthree\n");

    // Edit by hand, then done: the saved copy stays.
    fs::write(&notes, "one\ntwo and TWO\nthree\n").unwrap();
    let done = w.store.done(id).unwrap();
    assert_eq!(done.state, State::Resolved(How::Manual));
    assert!(saved.exists());
    assert_eq!(w.read("NOTES.md"), "one\ntwo and TWO\nthree\n");

    assert!(matches!(w.store.diff(99), Err(Error::NoSuchRecord(99))));
    assert!(matches!(
        w.store.take(99, Take::Mine),
        Err(Error::NoSuchRecord(99))
    ));
    assert!(matches!(w.store.done(99), Err(Error::NoSuchRecord(99))));
    // A saved copy that vanished is reported, not papered over.
    fs::remove_file(&saved).unwrap();
    assert!(matches!(
        w.store.take(id, Take::Saved),
        Err(Error::Missing(_))
    ));
    assert_eq!(w.read("NOTES.md"), "one\ntwo and TWO\nthree\n");
}

#[test]
fn binary_and_identical_diffs() {
    let w = World::new();
    w.write("logo.png", [0x89, b'P', b'N', b'G', 0, 1, 2, 3, 4]);
    let conflict = w.write(
        &format!("logo.{STAMP}-{DESKTOP}.png"),
        [0x89, b'P', b'N', b'G', 0, 9],
    );
    let id = w
        .resolve(&conflict, TranscriptHint::None)
        .record
        .unwrap()
        .id;
    assert_eq!(
        w.store.diff(id).unwrap(),
        DiffOutput::Binary {
            saved_size: Some(6),
            current_size: Some(9)
        }
    );
    // After a manual edit that makes them equal.
    let record = w.store.get(id).unwrap();
    fs::copy(record.saved.unwrap(), &record.current).unwrap();
    assert_eq!(w.store.diff(id).unwrap(), DiffOutput::Identical);
}

#[test]
fn identical_copies_leave_no_record() {
    let w = World::new();
    w.write("a.txt", "same\n");
    let conflict = w.write(&format!("a.{STAMP}-{DESKTOP}.txt"), "same\n");
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(outcome.action, Action::Identical);
    assert!(!outcome.notify && outcome.record.is_none());
    assert!(!conflict.exists());
    assert!(w.store.list().unwrap().is_empty());
    assert_eq!(notification(&[outcome]), None);
}

#[test]
fn a_deletion_that_won_keeps_the_surviving_copy() {
    let w = World::new();
    let conflict = w.write(&format!("todo.{STAMP}-{DESKTOP}.txt"), "still needed\n");
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(outcome.action, Action::Saved);
    assert_eq!(
        outcome.line(),
        "acme/todo.txt (deleted on desktop, your copy saved)"
    );
    let record = outcome.record.unwrap();
    assert_eq!(record.resolution, Resolution::DeletionKept);
    assert!(!w.root.join("todo.txt").exists() && !conflict.exists());
    match w.store.diff(record.id).unwrap() {
        DiffOutput::Text(text) => assert!(
            text.contains("(current, desktop's, missing)") && text.contains("-still needed"),
            "{text}"
        ),
        other => panic!("{other:?}"),
    }
    // --mine brings it back and keeps the copy.
    let taken = w.store.take(record.id, Take::Mine).unwrap();
    assert_eq!(w.read("todo.txt"), "still needed\n");
    assert!(taken.saved.unwrap().exists());
    assert_eq!(taken.resolution, Resolution::NewestKept);
}

#[test]
fn who_is_who() {
    // The device in the name wrote the winning version.
    let w = World::new();
    let line = |name: &str, loser: Option<&str>| {
        w.write("f.txt", "kept\n");
        let conflict = w.write(name, format!("lost {name}\n"));
        let mut request = w.request(&conflict, TranscriptHint::None);
        request.loser_machine = loser;
        let outcome = resolve(&request, &w.env(None)).unwrap();
        (outcome.detail.clone(), outcome.record.unwrap())
    };
    // This machine's version won; with no hint the loser has no name.
    let (detail, record) = line(&format!("f.{STAMP}-{LAPTOP}.txt"), None);
    assert_eq!(detail, "your newer kept, the other saved");
    assert_eq!(
        (record.current_from.side, record.saved_from.side),
        (Side::Mine, Side::Theirs)
    );
    assert_eq!(
        w.store.take(record.id, Take::Theirs).unwrap().state,
        State::Resolved(How::Theirs)
    );
    assert_eq!(w.read("f.txt"), format!("lost f.{STAMP}-{LAPTOP}.txt\n"));
    // The daemon knows who lost.
    let (detail, _) = line(
        &format!("f.sync-conflict-20261203-101501-{LAPTOP}.txt"),
        Some("desktop"),
    );
    assert_eq!(detail, "your newer kept, desktop's saved");
    // A third machine lost to the desktop.
    let (detail, record) = line(
        &format!("f.sync-conflict-20261203-101502-{DESKTOP}.txt"),
        Some("mini"),
    );
    assert_eq!(detail, "desktop's newer kept, mini's saved");
    assert_eq!(
        (record.current_from.side, record.saved_from.side),
        (Side::Theirs, Side::Theirs)
    );
    assert!(matches!(
        w.store.take(record.id, Take::Mine),
        Err(Error::UnknownSide(_))
    ));
    // An unknown device, or an old Syncthing name without one.
    let (detail, record) = line("f.sync-conflict-20261203-101503-AAAAAAA.txt", None);
    assert_eq!(detail, "newer kept, the other saved");
    assert!(matches!(
        w.store.take(record.id, Take::Mine),
        Err(Error::UnknownSide(_))
    ));
    assert!(matches!(
        w.store.take(record.id, Take::Theirs),
        Err(Error::UnknownSide(_))
    ));
    w.store.take(record.id, Take::Saved).unwrap();
    let (detail, record) = line("f.sync-conflict-20261203-101504.txt", Some("laptop"));
    assert_eq!(detail, "newer kept, yours saved");
    assert_eq!(
        (record.current_from.side, record.saved_from.side),
        (Side::Theirs, Side::Mine)
    );
    // A label from the adapter replaces the path.
    w.write("f.txt", "kept\n");
    let conflict = w.write(
        &format!("f.sync-conflict-20261203-101505-{DESKTOP}.txt"),
        "x\n",
    );
    let mut request = w.request(&conflict, TranscriptHint::Linear);
    request.label = Some("codex 7c2e");
    let outcome = resolve(&request, &w.env(None)).unwrap();
    assert_eq!(
        outcome.line(),
        "codex 7c2e (desktop's newer kept, yours saved)"
    );
    assert_eq!(outcome.kind, Kind::LinearTranscript);
}

// ------------------------------------------------------------ crash safety

#[test]
fn interrupted_set_aside_is_completed_by_the_next_call() {
    let w = World::new();
    w.write("NOTES.md", "desktop\n");
    let name = format!("NOTES.{STAMP}-{DESKTOP}.md");
    let conflict = w.write(&name, "laptop\n");
    let first = w.resolve(&conflict, TranscriptHint::None).record.unwrap();
    let saved = first.saved.clone().unwrap();

    // Died after copying to the store, before removing the conflict file
    // (the cross-device path): the file is back, the copy is there.
    w.write(&name, "laptop\n");
    let second = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(second.action, Action::Saved);
    assert_eq!(second.record.as_ref().unwrap().id, first.id);
    assert_eq!(second.record.unwrap().saved.unwrap(), saved);
    assert!(!conflict.exists());

    // Died after writing the record, before moving anything: the record
    // points at a copy that is not there yet.
    fs::remove_file(&saved).unwrap();
    w.write(&name, "laptop\n");
    let third = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(third.record.unwrap().id, first.id);
    assert_eq!(fs::read_to_string(&saved).unwrap(), "laptop\n");
    assert!(!conflict.exists());

    // Whatever happened, one record and one copy, and the newest in place.
    assert_eq!(w.store.list().unwrap().len(), 1);
    assert_eq!(files_under(w.store.dir()).len(), 3);
    assert_eq!(w.read("NOTES.md"), "desktop\n");
}

#[test]
fn a_different_file_never_replaces_a_saved_copy() {
    let w = World::new();
    w.write("NOTES.md", "desktop\n");
    let name = format!("NOTES.{STAMP}-{DESKTOP}.md");
    let conflict = w.write(&name, "first loser\n");
    let first = w.resolve(&conflict, TranscriptHint::None).record.unwrap();
    // The same name again with other content (should not happen, but a
    // saved copy must survive it).
    w.write(&name, "second loser\n");
    let second = w.resolve(&conflict, TranscriptHint::None).record.unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(
        fs::read_to_string(first.saved.unwrap()).unwrap(),
        "first loser\n"
    );
    let second_saved = second.saved.unwrap();
    assert!(second_saved.to_string_lossy().ends_with(".md.2"));
    assert_eq!(fs::read_to_string(second_saved).unwrap(), "second loser\n");
}

// -------------------------------------------------------------- transcripts

fn entry(uuid: &str, parent: Option<&str>, kind: &str, ts: &str, text: &str) -> String {
    let parent = parent.map_or("null".to_string(), |p| format!("\"{p}\""));
    format!(
        r#"{{"parentUuid":{parent},"isSidechain":false,"userType":"external","cwd":"/Users/me/src/acme","sessionId":"049921b8-1c1f-4a9e-9a53-0d9d6a2b7c11","version":"2.1.335","gitBranch":"main","type":"{kind}","message":{{"role":"{kind}","content":"{text}"}},"uuid":"{uuid}","timestamp":"{ts}"}}"#
    ) + "\n"
}

const SESSION: &str =
    ".roam/claude/projects/-Users-me-src-acme/049921b8-1c1f-4a9e-9a53-0d9d6a2b7c11";

#[test]
fn tree_transcript_is_merged() {
    let w = World::new();
    let u1 = entry(
        "u1",
        None,
        "user",
        "2026-12-03T18:00:00.000Z",
        "fix the limiter",
    );
    let u2 = entry(
        "u2",
        Some("u1"),
        "assistant",
        "2026-12-03T18:00:05.000Z",
        "done",
    );
    let l3 = entry(
        "l3",
        Some("u2"),
        "user",
        "2026-12-03T18:30:00.000Z",
        "laptop question",
    );
    let d3 = entry(
        "d3",
        Some("u2"),
        "user",
        "2026-12-03T19:40:00.000Z",
        "desktop question",
    );
    let d4 = entry(
        "d4",
        Some("d3"),
        "assistant",
        "2026-12-03T19:40:12.000Z",
        "desktop answer",
    );
    let original = w.write(&format!("{SESSION}.jsonl"), format!("{u1}{u2}{d3}{d4}"));
    fs::set_permissions(&original, fs::Permissions::from_mode(0o600)).unwrap();
    // The laptop's copy was caught mid-write: its last line is cut.
    let conflict = w.write(
        &format!("{SESSION}.{STAMP}-{DESKTOP}.jsonl"),
        format!("{u1}{u2}{l3}{}", &d3[..40]),
    );

    let mut request = w.request(&conflict, TranscriptHint::Tree);
    request.label = Some("claude 049921b8");
    let outcome = resolve(&request, &w.env(None)).unwrap();
    assert_eq!(outcome.kind, Kind::TreeTranscript);
    assert_eq!(outcome.action, Action::Merged { added: 1 });
    assert_eq!(outcome.line(), "claude 049921b8 (merged ✓)");
    assert!(!outcome.notify);
    // Both branches, the newest one last and chained after the older one,
    // so resume shows both.
    let d3_chained = d3.replace(r#""parentUuid":"u2""#, r#""parentUuid":"l3""#);
    assert_eq!(
        fs::read_to_string(&original).unwrap(),
        format!("{u1}{u2}{l3}{d3_chained}{d4}")
    );
    assert_eq!(mode(&original), 0o600);
    assert!(!conflict.exists());
    assert_eq!(
        files_under(original.parent().unwrap()),
        vec![original.clone()]
    );
    // Recorded as settled, with nothing set aside.
    let record = outcome.record.unwrap();
    assert_eq!(record.state, State::Resolved(How::Auto));
    assert_eq!(record.resolution, Resolution::Merged { added: 1 });
    assert_eq!(record.saved, None);
    assert!(w.store.pending().unwrap().is_empty());
    assert!(matches!(
        w.store.diff(record.id),
        Err(Error::NoSavedCopy(..))
    ));
    assert!(matches!(
        w.store.take(record.id, Take::Mine),
        Err(Error::NoSavedCopy(..))
    ));
    assert_eq!(files_under(w.store.dir()).len(), 2, "index and lock only");

    // Interrupted after writing the merge, before removing the conflict
    // file: the next call finds nothing to add and finishes.
    let merged = fs::read_to_string(&original).unwrap();
    w.write(
        &format!("{SESSION}.{STAMP}-{DESKTOP}.jsonl"),
        format!("{u1}{u2}{l3}"),
    );
    let again = resolve(&request, &w.env(None)).unwrap();
    assert_eq!(again.action, Action::Merged { added: 0 });
    assert_eq!(again.record.unwrap().id, record.id);
    assert_eq!(fs::read_to_string(&original).unwrap(), merged);
    assert!(!conflict.exists());
}

#[test]
fn tree_transcript_where_the_kept_copy_is_the_older_branch() {
    // Syncthing picks by modification time; the entries decide what is
    // newest for resume.
    let w = World::new();
    let u1 = entry("u1", None, "user", "2026-12-03T18:00:00.000Z", "q");
    let old = entry(
        "old",
        Some("u1"),
        "user",
        "2026-12-03T18:30:00.000Z",
        "older branch",
    );
    let new = entry(
        "new",
        Some("u1"),
        "user",
        "2026-12-03T19:40:00.000Z",
        "newer branch",
    );
    let original = w.write(&format!("{SESSION}.jsonl"), format!("{u1}{old}"));
    let conflict = w.write(
        &format!("{SESSION}.{STAMP}-{DESKTOP}.jsonl"),
        format!("{u1}{new}"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::Tree);
    assert_eq!(outcome.action, Action::Merged { added: 1 });
    let new_chained = new.replace(r#""parentUuid":"u1""#, r#""parentUuid":"old""#);
    assert_eq!(
        fs::read_to_string(&original).unwrap(),
        format!("{u1}{old}{new_chained}")
    );
}

#[test]
fn tree_transcript_with_a_clashing_entry_keeps_the_other_copy() {
    let w = World::new();
    let a1 = entry("a", None, "user", "2026-12-03T18:00:00.000Z", "one version");
    let a2 = entry(
        "a",
        None,
        "user",
        "2026-12-03T18:00:00.000Z",
        "another version",
    );
    let b = entry(
        "b",
        Some("a"),
        "assistant",
        "2026-12-03T18:00:05.000Z",
        "answer",
    );
    let original = w.write(&format!("{SESSION}.jsonl"), &a1);
    let conflict = w.write(
        &format!("{SESSION}.{STAMP}-{DESKTOP}.jsonl"),
        format!("{a2}{b}"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::Tree);
    // `b` is merged in; the two versions of `a` cannot both be, so the
    // whole losing file is kept and the user is told.
    assert_eq!(fs::read_to_string(&original).unwrap(), format!("{a2}{b}"));
    assert_eq!(outcome.detail, "merged, differing copy saved");
    assert!(outcome.notify);
    let record = outcome.record.unwrap();
    assert_eq!(record.state, State::Open);
    assert_eq!(
        fs::read_to_string(record.saved.unwrap()).unwrap(),
        format!("{a2}{b}")
    );
    assert!(!conflict.exists());
}

#[test]
fn tree_transcript_deleted_on_the_other_side_is_saved() {
    let w = World::new();
    let conflict = w.write(
        &format!("{SESSION}.{STAMP}-{DESKTOP}.jsonl"),
        entry("a", None, "user", "2026-12-03T18:00:00Z", "q"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::Tree);
    assert_eq!(outcome.action, Action::Saved);
    assert_eq!(outcome.record.unwrap().resolution, Resolution::DeletionKept);
    assert!(!w.root.join(format!("{SESSION}.jsonl")).exists());
}

#[test]
fn linear_transcript_newest_wins() {
    let w = World::new();
    let rel = ".roam/codex/sessions/2026/12/03/rollout-2026-12-03T18-00-00-7c2e4f5a";
    let newest = "{\"timestamp\":\"2026-12-03T19:40:00.000Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"7c2e4f5a\"}}\n{\"timestamp\":\"2026-12-03T19:40:05.000Z\",\"type\":\"response_item\",\"payload\":{\"role\":\"user\"}}\n";
    let older = "{\"timestamp\":\"2026-12-03T19:40:00.000Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"7c2e4f5a\"}}\n";
    w.write(&format!("{rel}.jsonl"), newest);
    let conflict = w.write(&format!("{rel}.{STAMP}-{DESKTOP}.jsonl"), older);
    let outcome = w.resolve(&conflict, TranscriptHint::Linear);
    assert_eq!(outcome.kind, Kind::LinearTranscript);
    assert_eq!(outcome.action, Action::Saved);
    assert!(outcome.notify);
    assert_eq!(w.read(&format!("{rel}.jsonl")), newest);
    let record = outcome.record.unwrap();
    assert_eq!(fs::read_to_string(record.saved.unwrap()).unwrap(), older);
    assert_eq!(record.kind, Kind::LinearTranscript);
}

// ---------------------------------------------------------------------- git

const OLD: &str = "1111111111111111111111111111111111111111";
const NEW: &str = "2222222222222222222222222222222222222222";

#[test]
fn branch_ref_newest_wins_other_commit_kept() {
    let w = World::new();
    let branch = w.write("infra/.git/refs/heads/feature/x", format!("{NEW}\n"));
    let conflict = w.write(
        &format!("infra/.git/refs/heads/feature/x.{STAMP}-{DESKTOP}"),
        format!("{OLD}\n"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    let ref_name = "refs/roam/conflicts/laptop/feature/x".to_string();
    assert_eq!(outcome.kind, Kind::GitRef);
    assert_eq!(
        outcome.action,
        Action::RefKept {
            ref_name: ref_name.clone()
        }
    );
    assert_eq!(
        outcome.line(),
        "acme/infra branch feature/x (desktop won, yours kept as roam/conflicts/laptop/feature/x)"
    );
    assert!(outcome.notify);
    assert_eq!(fs::read_to_string(&branch).unwrap(), format!("{NEW}\n"));
    let kept = w.root.join("infra/.git").join(&ref_name);
    assert_eq!(fs::read_to_string(&kept).unwrap(), format!("{OLD}\n"));
    assert!(!conflict.exists());
    let record = outcome.record.unwrap();
    assert_eq!(record.saved.as_deref(), Some(kept.as_path()));
    assert_eq!(
        record.resolution,
        Resolution::RefKept {
            ref_name,
            branch_deleted: false
        }
    );
    // Nothing of a ref conflict goes to the store.
    assert_eq!(files_under(w.store.dir()).len(), 2);

    // diff and take work on the two ref files.
    match w.store.diff(record.id).unwrap() {
        DiffOutput::Text(text) => assert!(text.contains(&format!("-{OLD}\n+{NEW}\n")), "{text}"),
        other => panic!("{other:?}"),
    }
    w.store.take(record.id, Take::Mine).unwrap();
    assert_eq!(fs::read_to_string(&branch).unwrap(), format!("{OLD}\n"));
    assert_eq!(fs::read_to_string(&kept).unwrap(), format!("{NEW}\n"));

    // A second conflict on the same branch never overwrites the first ref.
    let conflict = w.write(
        &format!("infra/.git/refs/heads/feature/x.sync-conflict-20261204-090000-{DESKTOP}"),
        "3333333333333333333333333333333333333333\n",
    );
    let second = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(
        second.action,
        Action::RefKept {
            ref_name: "refs/roam/conflicts/laptop/feature/x-2".to_string()
        }
    );
    assert_eq!(fs::read_to_string(&kept).unwrap(), format!("{NEW}\n"));
    assert_eq!(second.record.unwrap().id, record.id + 1);
}

#[test]
fn branch_ref_edge_cases() {
    let w = World::new();
    // Same commit on both sides: nothing to keep.
    w.write(".git/refs/heads/main", format!("{NEW}\n"));
    let conflict = w.write(
        &format!(".git/refs/heads/main.{STAMP}-{DESKTOP}"),
        format!("{NEW}\n"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(outcome.action, Action::Identical);
    assert_eq!(outcome.display, "acme branch main");
    assert!(!conflict.exists() && w.store.list().unwrap().is_empty());
    assert!(!w.root.join(".git/refs/roam").exists());

    // Not an object ID: kept in the store like any other file.
    let conflict = w.write(
        &format!(".git/refs/heads/main.sync-conflict-20261203-101501-{DESKTOP}"),
        "ref: refs/heads/other\n",
    );
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(outcome.action, Action::Saved);
    assert!(
        outcome
            .record
            .unwrap()
            .saved
            .unwrap()
            .starts_with(w.store.dir())
    );

    // The branch was deleted on the winning side: the commit stays
    // reachable, and --mine restores the branch.
    let conflict = w.write(
        &format!(".git/refs/heads/gone.{STAMP}-{DESKTOP}"),
        format!("{OLD}\n"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(
        outcome.detail,
        "branch deleted on desktop, yours kept as roam/conflicts/laptop/gone"
    );
    let record = outcome.record.unwrap();
    assert_eq!(
        w.read(".git/refs/roam/conflicts/laptop/gone"),
        format!("{OLD}\n")
    );
    w.store.take(record.id, Take::Mine).unwrap();
    assert_eq!(w.read(".git/refs/heads/gone"), format!("{OLD}\n"));
    assert_eq!(
        w.read(".git/refs/roam/conflicts/laptop/gone"),
        format!("{OLD}\n")
    );

    // A branch named like a file extension (release-1.2).
    w.write(".git/refs/heads/release-1.2", format!("{NEW}\n"));
    let conflict = w.write(
        &format!(".git/refs/heads/release-1.{STAMP}-{DESKTOP}.2"),
        format!("{OLD}\n"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(
        outcome.action,
        Action::RefKept {
            ref_name: "refs/roam/conflicts/laptop/release-1.2".to_string()
        }
    );

    // The ref cannot be written (a file sits where a folder is needed):
    // the store takes the copy instead.
    w.write("blocked/.git/refs/heads/main", format!("{NEW}\n"));
    w.write("blocked/.git/refs/roam", "in the way");
    let conflict = w.write(
        &format!("blocked/.git/refs/heads/main.{STAMP}-{DESKTOP}"),
        format!("{OLD}\n"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(outcome.action, Action::Saved);
    assert_eq!(
        fs::read_to_string(outcome.record.unwrap().saved.unwrap()).unwrap(),
        format!("{OLD}\n")
    );
}

/// With a real git, in a temp repo, isolated from the user's git config.
#[test]
fn kept_ref_is_a_real_git_ref() {
    let w = World::new();
    let repo = w.root.join("api");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .env_remove("GIT_DIR")
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    if git(&["init", "-q", "-b", "main"]).is_none() {
        return; // No git here: the fixture-based tests above still run.
    }
    fs::write(repo.join("f"), "1\n").unwrap();
    git(&["add", "f"]).unwrap();
    git(&["commit", "-q", "-m", "base"]).unwrap();
    let base = git(&["rev-parse", "HEAD"]).unwrap();
    // The laptop's commit, then the desktop's on top of the same base.
    fs::write(repo.join("f"), "laptop\n").unwrap();
    git(&["commit", "-q", "-am", "laptop"]).unwrap();
    let laptop = git(&["rev-parse", "HEAD"]).unwrap();
    git(&["reset", "-q", "--hard", &base]).unwrap();
    fs::write(repo.join("f"), "desktop\n").unwrap();
    git(&["commit", "-q", "-am", "desktop"]).unwrap();
    let desktop = git(&["rev-parse", "HEAD"]).unwrap();

    let conflict = repo.join(format!(".git/refs/heads/main.{STAMP}-{DESKTOP}"));
    fs::write(&conflict, format!("{laptop}\n")).unwrap();
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(
        outcome.action,
        Action::RefKept {
            ref_name: "refs/roam/conflicts/laptop/main".to_string()
        }
    );

    assert_eq!(git(&["rev-parse", "refs/heads/main"]).unwrap(), desktop);
    assert_eq!(
        git(&["rev-parse", "refs/roam/conflicts/laptop/main"]).unwrap(),
        laptop
    );
    assert!(git(&["fsck", "--strict"]).is_some());
    // The laptop's commit survives a gc that drops unreachable objects,
    // and a second resolver still finds the packed ref.
    git(&["reflog", "expire", "--expire=now", "--all"]).unwrap();
    git(&["gc", "-q", "--prune=now"]).unwrap();
    assert_eq!(git(&["cat-file", "-t", &laptop]).unwrap(), "commit");
    fs::write(&conflict, format!("{laptop}\n")).unwrap();
    let again = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(
        again.action,
        Action::RefKept {
            ref_name: "refs/roam/conflicts/laptop/main".to_string()
        }
    );
    assert_eq!(
        git(&["rev-parse", "refs/roam/conflicts/laptop/main"]).unwrap(),
        laptop
    );
}

struct FakeGit {
    calls: Mutex<Vec<(PathBuf, Vec<String>)>>,
    fail: bool,
}

impl GitRunner for FakeGit {
    fn run(&self, cwd: &Path, args: &[&str]) -> std::io::Result<bool> {
        self.calls.lock().unwrap().push((
            cwd.to_path_buf(),
            args.iter().map(|a| a.to_string()).collect(),
        ));
        if self.fail {
            Err(std::io::Error::other("no git"))
        } else {
            Ok(false)
        }
    }
}

#[test]
fn git_bookkeeping_is_dropped_and_the_index_refreshed() {
    let w = World::new();
    w.write("api/.git/index", "newest index");
    let name = format!("api/.git/index.{STAMP}-{DESKTOP}");

    // Without a runner the caller is told to refresh.
    let conflict = w.write(&name, "older index");
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(outcome.kind, Kind::GitBookkeeping);
    assert_eq!(outcome.action, Action::Dropped);
    assert_eq!(outcome.index_needs_refresh, Some(w.root.join("api/.git")));
    assert!(!outcome.notify && outcome.record.is_none());
    assert!(!conflict.exists());
    assert_eq!(w.read("api/.git/index"), "newest index");

    // With one, it runs in the work tree; a non-zero exit is fine.
    let git = FakeGit {
        calls: Mutex::new(Vec::new()),
        fail: false,
    };
    let conflict = w.write(&name, "older index");
    let outcome = resolve(
        &w.request(&conflict, TranscriptHint::None),
        &w.env(Some(&git)),
    )
    .unwrap();
    assert_eq!(outcome.index_needs_refresh, None);
    assert_eq!(
        *git.calls.lock().unwrap(),
        vec![(
            w.root.join("api"),
            vec![
                "update-index".to_string(),
                "-q".to_string(),
                "--refresh".to_string()
            ]
        )]
    );
    // If git cannot run, the flag comes back.
    let broken = FakeGit {
        calls: Mutex::new(Vec::new()),
        fail: true,
    };
    let conflict = w.write(&name, "older index");
    let outcome = resolve(
        &w.request(&conflict, TranscriptHint::None),
        &w.env(Some(&broken)),
    )
    .unwrap();
    assert_eq!(outcome.index_needs_refresh, Some(w.root.join("api/.git")));

    // The other bookkeeping files: dropped, no refresh, git not called.
    for rel in [
        "FETCH_HEAD",
        "ORIG_HEAD",
        "logs/HEAD",
        "logs/refs/heads/main",
        "refs/remotes/origin/main",
    ] {
        w.write(&format!("api/.git/{rel}"), "newest");
        let conflict = w.write(&format!("api/.git/{rel}.{STAMP}-{DESKTOP}"), "older");
        let outcome = resolve(
            &w.request(&conflict, TranscriptHint::None),
            &w.env(Some(&git)),
        )
        .unwrap();
        assert_eq!(
            (outcome.action, outcome.index_needs_refresh),
            (Action::Dropped, None),
            "{rel}"
        );
        assert!(!conflict.exists());
    }
    assert_eq!(git.calls.lock().unwrap().len(), 1);
    // A linked work tree's index: the caller refreshes, roam does not guess.
    w.write("api/.git/worktrees/wt/index", "newest");
    let conflict = w.write(
        &format!("api/.git/worktrees/wt/index.{STAMP}-{DESKTOP}"),
        "older",
    );
    let outcome = resolve(
        &w.request(&conflict, TranscriptHint::None),
        &w.env(Some(&git)),
    )
    .unwrap();
    assert_eq!(
        outcome.index_needs_refresh,
        Some(w.root.join("api/.git/worktrees/wt"))
    );

    assert!(w.store.list().unwrap().is_empty());
    assert!(
        !w.store.dir().exists(),
        "dropping bookkeeping never touches the store"
    );
}

#[test]
fn packed_refs_is_handled_like_any_other_file() {
    let w = World::new();
    w.write(
        "api/.git/packed-refs",
        format!("# pack-refs with: peeled fully-peeled sorted \n{NEW} refs/heads/main\n"),
    );
    let conflict = w.write(
        &format!("api/.git/packed-refs.{STAMP}-{DESKTOP}"),
        format!("# pack-refs with: peeled fully-peeled sorted \n{OLD} refs/heads/main\n"),
    );
    let outcome = w.resolve(&conflict, TranscriptHint::None);
    assert_eq!(
        (outcome.kind, &outcome.action),
        (Kind::Other, &Action::Saved)
    );
    assert_eq!(
        outcome.line(),
        "acme/api/.git/packed-refs (desktop's newer kept, yours saved)"
    );
    let saved = outcome.record.unwrap().saved.unwrap();
    assert_eq!(
        saved,
        w.store.dir().join(format!(
            "2026-12-03/acme/api/.git/packed-refs.{STAMP}-{DESKTOP}"
        ))
    );
    assert!(fs::read_to_string(saved).unwrap().contains(OLD));
}

// ------------------------------------------------------------------- errors

#[test]
fn bad_requests_are_errors_and_touch_nothing() {
    let w = World::new();
    let plain = w.write("NOTES.md", "x");
    assert!(matches!(
        resolve(&w.request(&plain, TranscriptHint::None), &w.env(None)),
        Err(Error::NotAConflict(_))
    ));
    let elsewhere = w
        .root
        .parent()
        .unwrap()
        .join(format!("b.{STAMP}-{DESKTOP}.md"));
    fs::write(&elsewhere, "x").unwrap();
    assert!(matches!(
        resolve(&w.request(&elsewhere, TranscriptHint::None), &w.env(None)),
        Err(Error::OutsideRoot { .. })
    ));
    let sneaky = w.root.join(format!("../b.{STAMP}-{DESKTOP}.md"));
    assert!(matches!(
        resolve(&w.request(&sneaky, TranscriptHint::None), &w.env(None)),
        Err(Error::OutsideRoot { .. })
    ));
    let dir = w.root.join(format!("dir.{STAMP}-{DESKTOP}"));
    fs::create_dir_all(&dir).unwrap();
    assert!(matches!(
        resolve(&w.request(&dir, TranscriptHint::None), &w.env(None)),
        Err(Error::NotAFile(_))
    ));
    // A conflict file that never existed: nothing to do, not an error.
    let ghost = w.root.join(format!("ghost.{STAMP}-{DESKTOP}.md"));
    let outcome = w.resolve(&ghost, TranscriptHint::None);
    assert_eq!(
        (outcome.action, outcome.record, outcome.notify),
        (Action::AlreadyGone, None, false)
    );
    assert!(elsewhere.exists() && plain.exists() && dir.exists());
    assert!(!w.store.dir().exists());
    // A damaged index is reported and left alone.
    fs::create_dir_all(w.store.dir()).unwrap();
    fs::write(w.store.dir().join("index.json"), "{ not json").unwrap();
    let conflict = w.write(&format!("NOTES.{STAMP}-{DESKTOP}.md"), "y");
    assert!(resolve(&w.request(&conflict, TranscriptHint::None), &w.env(None)).is_err());
    assert!(
        conflict.exists(),
        "the losing copy stays put when it cannot be recorded"
    );
    assert_eq!(
        fs::read_to_string(w.store.dir().join("index.json")).unwrap(),
        "{ not json"
    );
}

// ------------------------------------------------------- store and batches

#[test]
fn scan_resolve_all_and_notify() {
    let w = World::new();
    w.write("NOTES.md", "desktop\n");
    w.write(&format!("NOTES.{STAMP}-{DESKTOP}.md"), "laptop\n");
    w.write("a/b.txt", "desktop\n");
    w.write(&format!("a/b.{STAMP}-{DESKTOP}.txt"), "laptop\n");
    w.write("c.txt", "x\n");
    w.write(&format!("c.{STAMP}-{DESKTOP}.txt"), "y\n");
    w.write("d.txt", "x\n");
    w.write(&format!("d.{STAMP}-{DESKTOP}.txt"), "y\n");
    w.write("api/.git/index", "new");
    w.write(&format!("api/.git/index.{STAMP}-{DESKTOP}"), "old");
    w.write("api/.git/refs/heads/main", format!("{NEW}\n"));
    w.write(
        &format!("api/.git/refs/heads/main.{STAMP}-{DESKTOP}"),
        format!("{OLD}\n"),
    );
    let session = format!("{SESSION}.jsonl");
    w.write(
        &session,
        entry("a", None, "user", "2026-12-03T18:00:00Z", "q"),
    );
    w.write(
        &format!("{SESSION}.{STAMP}-{DESKTOP}.jsonl"),
        entry("b", None, "user", "2026-12-03T17:00:00Z", "q"),
    );

    let hint = |original: &Path| {
        if original.extension().is_some_and(|e| e == "jsonl") {
            TranscriptHint::Tree
        } else {
            TranscriptHint::None
        }
    };
    let outcomes: Vec<Outcome> = resolve_all(&w.root, "laptop", &hint, &w.env(None))
        .unwrap()
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(outcomes.len(), 7);
    assert!(roam_conflicts::scan(&w.root).unwrap().is_empty());
    assert_eq!(
        notification(&outcomes).unwrap(),
        "5 conflicts: acme/NOTES.md (desktop's newer kept, yours saved), acme/a/b.txt (desktop's newer kept, yours saved), \
         acme/api branch main (desktop won, yours kept as roam/conflicts/laptop/main), and 2 more"
    );
    let refresh: Vec<_> = outcomes
        .iter()
        .filter_map(|o| o.index_needs_refresh.clone())
        .collect();
    assert_eq!(refresh, vec![w.root.join("api/.git")]);

    // Numbers are stable: in order of detection (path order within one
    // scan; the index conflict gets none), never renumbered.
    let list = w.store.list().unwrap();
    assert_eq!(
        list.iter().map(|r| r.id).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6]
    );
    assert_eq!(
        list.iter().map(|r| r.kind).collect::<Vec<_>>(),
        [
            Kind::TreeTranscript,
            Kind::Other,
            Kind::Other,
            Kind::GitRef,
            Kind::Other,
            Kind::Other
        ]
    );
    assert_eq!(w.store.pending().unwrap().len(), 5);
    w.store.done(3).unwrap();
    w.store.take(5, Take::Mine).unwrap();
    assert_eq!(
        w.store
            .pending()
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        [2, 4, 6]
    );
    // Pruning closed records: copies stay unless asked, numbers move on.
    let far_future = i64::MAX;
    assert_eq!(
        w.store.prune(far_future, false).unwrap(),
        1,
        "only the merge, which has no copy"
    );
    assert_eq!(w.store.list().unwrap().len(), 5);
    let saved_3 = w.store.get(3).unwrap().saved.unwrap();
    assert_eq!(w.store.prune(far_future, true).unwrap(), 2);
    assert!(!saved_3.exists());
    assert_eq!(
        w.store
            .list()
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        [2, 4, 6]
    );
    // The kept git ref (record 4) is never deleted by a prune.
    w.store.done(4).unwrap();
    assert_eq!(w.store.prune(far_future, true).unwrap(), 1);
    assert!(
        w.root
            .join("api/.git/refs/roam/conflicts/laptop/main")
            .exists()
    );
    w.write("e.txt", "x\n");
    let conflict = w.write(&format!("e.{STAMP}-{DESKTOP}.txt"), "y\n");
    assert_eq!(
        w.resolve(&conflict, TranscriptHint::None)
            .record
            .unwrap()
            .id,
        7
    );
}

#[test]
fn concurrent_resolvers_share_the_store() {
    let w = World::new();
    let conflicts: Vec<PathBuf> = (0..24)
        .map(|i| {
            w.write(&format!("f{i}.txt"), "desktop\n");
            w.write(
                &format!("f{i}.{STAMP}-{DESKTOP}.txt"),
                format!("laptop {i}\n"),
            )
        })
        .collect();
    std::thread::scope(|scope| {
        for chunk in conflicts.chunks(6) {
            let w = &w;
            scope.spawn(move || {
                for conflict in chunk {
                    w.resolve(conflict, TranscriptHint::None);
                    // The CLI reading while the daemon writes.
                    w.store.list().unwrap();
                }
            });
        }
    });
    let mut ids: Vec<u64> = w.store.list().unwrap().iter().map(|r| r.id).collect();
    ids.sort();
    assert_eq!(ids, (1..=24).collect::<Vec<u64>>());
    for record in w.store.list().unwrap() {
        let saved = fs::read_to_string(record.saved.unwrap()).unwrap();
        assert!(saved.starts_with("laptop "));
    }
    assert_eq!(files_under(&w.root).len(), 24);
}

// BUG-4: per-machine git files never become conflicts to review.
#[test]
fn per_machine_git_files_are_dropped_everywhere() {
    let w = World::new();
    for rel in [
        "api/.git/COMMIT_EDITMSG",
        "api/.git/gc.log",
        "api/.git/packed-refs.lock",
        "api/.git/refs/heads/main.lock",
        "api/.git/objects/info/commit-graph",
        "api/.git/objects/info/commit-graphs/commit-graph-chain",
        "api/.git/info/refs",
        "api/.git/hooks/pre-push.sample",
        "api/.git/worktrees/wt/COMMIT_EDITMSG",
        "api/.git/modules/vendor/lib/COMMIT_EDITMSG",
        "api/.git/modules/vendor/lib/gc.log",
    ] {
        let original = w.write(rel, "newest\n");
        let conflict = w.write(&format!("{rel}.{STAMP}-{DESKTOP}"), "older\n");
        let outcome = w.resolve(&conflict, TranscriptHint::None);
        assert_eq!(outcome.kind, Kind::GitBookkeeping, "{rel}");
        assert_eq!(outcome.action, Action::Dropped, "{rel}");
        assert!(!outcome.notify && outcome.record.is_none(), "{rel}");
        assert_eq!(outcome.index_needs_refresh, None, "{rel}");
        assert!(!conflict.exists(), "{rel}");
        assert_eq!(fs::read_to_string(original).unwrap(), "newest\n", "{rel}");
    }
    assert!(!w.store.dir().exists());
}

#[test]
fn in_progress_git_state_is_kept_for_review() {
    let w = World::new();
    for rel in [
        "api/.git/MERGE_MSG",
        "api/.git/MERGE_HEAD",
        "api/.git/TAG_EDITMSG",
        "api/.git/SQUASH_MSG",
        "api/.git/BISECT_LOG",
        "api/.git/rebase-merge/git-rebase-todo",
        "api/.git/hooks/pre-commit",
        "api/.git/modules/vendor/lib/MERGE_MSG",
    ] {
        w.write(rel, "newest\n");
        let conflict = w.write(
            &format!("{rel}.{STAMP}-{DESKTOP}"),
            "older, written by hand\n",
        );
        let outcome = w.resolve(&conflict, TranscriptHint::None);
        assert_eq!(
            (outcome.kind, &outcome.action),
            (Kind::Other, &Action::Saved),
            "{rel}"
        );
        assert!(outcome.notify, "{rel}");
        let saved = outcome.record.unwrap().saved.unwrap();
        assert_eq!(
            fs::read_to_string(saved).unwrap(),
            "older, written by hand\n",
            "{rel}"
        );
    }
}

#[test]
fn pack_index_dropped_only_when_the_pack_matches() {
    let w = World::new();
    let pack_dir = "api/.git/objects/pack";
    w.write(&format!("{pack_dir}/pack-0123abcd.pack"), "PACK same");
    w.write(&format!("{pack_dir}/pack-0123abcd.idx"), "idx newest");
    let idx_conflict = w.write(
        &format!("{pack_dir}/pack-0123abcd.{STAMP}-{DESKTOP}.idx"),
        "idx older",
    );
    // The pack has an identical conflict copy of its own: still the same.
    w.write(
        &format!("{pack_dir}/pack-0123abcd.{STAMP}-{DESKTOP}.pack"),
        "PACK same",
    );
    let outcome = w.resolve(&idx_conflict, TranscriptHint::None);
    assert_eq!(
        (outcome.kind, outcome.action),
        (Kind::GitBookkeeping, Action::Dropped)
    );
    assert!(!idx_conflict.exists());

    // The packs differ: neither the index nor the pack is thrown away.
    w.write(
        &format!("{pack_dir}/pack-0123abcd.{STAMP}-{DESKTOP}.pack"),
        "PACK different",
    );
    let idx_conflict = w.write(
        &format!("{pack_dir}/pack-0123abcd.{STAMP}-{DESKTOP}.idx"),
        "idx older",
    );
    let outcome = w.resolve(&idx_conflict, TranscriptHint::None);
    assert_eq!((outcome.kind, outcome.action), (Kind::Other, Action::Saved));

    // The pack is gone on the winning side (repacked): keep the index too.
    w.write(&format!("{pack_dir}/pack-4567.idx"), "idx newest");
    let orphan = w.write(
        &format!("{pack_dir}/pack-4567.{STAMP}-{DESKTOP}.bitmap"),
        "bitmap older",
    );
    let outcome = w.resolve(&orphan, TranscriptHint::None);
    assert_eq!((outcome.kind, outcome.action), (Kind::Other, Action::Saved));
}
