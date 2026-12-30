//! A cleanup, asked for or automatic, removes what Scopelet can recognise as
//! its own by name and content, and nothing else.
use scopelet::store::{Store, digest};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

fn write_aged(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    age(path);
}

fn age(path: &Path) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(40 * 86400))
        .unwrap();
}

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Store::open(Some(dir.path().join("cache"))).unwrap();
        Self { dir }
    }
    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }
    fn run(&self, args: &[&str], input: &str) -> Vec<u8> {
        let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
            .env("SCOPELET_CONFIG_DIR", self.path("config"))
            .env("SCOPELET_CACHE_DIR", self.path("cache"))
            .env_remove("SCOPELET_AUTO_CLEAN")
            .args(args)
            .write_stdin(input)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    }
    /// Both cleanups: the one a user asks for and the daily one.
    fn clean(&self, automatic: bool) {
        if automatic {
            let stamp = self.path("cache/last-clean");
            if !stamp.exists() {
                fs::write(&stamp, b"").unwrap();
            }
            age(&stamp);
            self.run(&["compress"], "small\n");
        } else {
            self.run(&["clean", "--older-days", "30"], "");
        }
    }
}

/// Every file with another name or another content than Scopelet's stays, in
/// each directory a cleanup reads.
#[test]
fn cleanup_leaves_every_file_it_cannot_recognise() {
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let waiting = format!("{:020}-77", 1);
    let change = br#"{"shown":["00112233445566ff"]}"#;
    let state = br#"{"seen":[],"anchors":[]}"#;
    let run = format!(r#"{{"artifact":"artifact:{a}","at":1}}"#);
    let index = json!({"blob":format!("blob:{a}"),"offsets":[0,2],"checksum":b}).to_string();
    let foreign: Vec<(String, &[u8])> = vec![
        // Another name, whatever it holds.
        ("config/sessions/pending/notes.txt".into(), b"mine"),
        ("config/sessions/pending/changes.json".into(), change),
        (format!("config/sessions/pending/{a}-notes"), change),
        (format!("config/sessions/pending/{a}-1-1"), change),
        (format!("config/sessions/pending/{a}-{waiting}.bak"), change),
        (format!("config/sessions/{}", "D".repeat(64)), state),
        ("config/sessions/notes.txt".into(), state),
        ("cache/last-runs/notes.txt".into(), run.as_bytes()),
        ("cache/last-runs/ABCDEF0123456789".into(), run.as_bytes()),
        ("cache/line-index-v1/notes.txt".into(), index.as_bytes()),
        // The name of an item, but not what Scopelet writes there.
        (format!("config/sessions/pending/{b}-{waiting}"), b"mine"),
        (format!("config/sessions/{a}"), b"mine"),
        (format!("config/sessions/{b}"), br#"{"a":"document"}"#),
        (format!("config/sessions/{}", "c".repeat(64)), b"[]"),
        ("cache/last-runs/none".into(), b"mine"),
        ("cache/last-runs/0123456789abcdef".into(), b"{}"),
        (format!("cache/line-index-v1/{a}"), b"mine"),
        (format!("cache/line-index-v1/{b}"), index.as_bytes()),
        (format!("cache/artifacts/{a}"), b"mine"),
        (format!("cache/blobs/{a}"), b"mine"),
    ];
    for automatic in [false, true] {
        let home = Home::new();
        for (path, bytes) in &foreign {
            write_aged(&home.path(path), bytes);
        }
        home.clean(automatic);
        let gone: Vec<_> = foreign
            .iter()
            .filter(|(path, bytes)| fs::read(home.path(path)).ok().as_deref() != Some(bytes))
            .map(|(path, _)| path)
            .collect();
        assert!(gone.is_empty(), "automatic={automatic}: {gone:#?}");
    }
}

/// The other half: what this version and earlier ones wrote still goes.
#[test]
fn cleanup_removes_what_every_version_wrote() {
    let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
    let temporary = ".scopelet-write-AbCd12345678";
    for automatic in [false, true] {
        let home = Home::new();
        let store = Store::open(Some(home.path("cache"))).unwrap();
        let blob = store.put("blob", b"original\n").unwrap();
        let artifact = store.put("artifact", br#"{"schema_version":1}"#).unwrap();
        let mut ours: Vec<PathBuf> = [(&blob, "blobs"), (&artifact, "artifacts")]
            .iter()
            .map(|(id, folder)| home.path(&format!("cache/{folder}/{}", &id[id.len() - 64..])))
            .collect();
        ours.iter().for_each(|path| age(path));
        let index =
            json!({"blob":format!("blob:{a}"),"offsets":[0,2],"checksum":digest(b"x")}).to_string();
        let run = format!(r#"{{"artifact":"artifact:{a}","program":"cargo","at":1}}"#);
        for (path, bytes) in [
            // A bare mode, as versions before 0.8 wrote it, then a state.
            (format!("config/sessions/{a}"), &br#""caveman""#[..]),
            (
                format!("config/sessions/{b}"),
                br#"{"mode":"default","seen":["00112233445566ff"],"anchors":["x_y"]}"#,
            ),
            (
                format!("config/sessions/{c}"),
                br#"{"seen":[],"anchors":[],"failures":[["00112233445566ff",2]],"nudged":true}"#,
            ),
            (
                format!("config/sessions/pending/{a}-01767225600000000000-4242"),
                br#"{"prompted":{"mode":"default","anchors":["x_y"]}}"#,
            ),
            (
                format!("config/sessions/pending/{b}-01767225600000000000-1"),
                br#"{"failed":"00112233445566ff"}"#,
            ),
            // Left by writes that were killed.
            (format!("config/sessions/{temporary}"), b"{\"se"),
            (format!("config/sessions/pending/{temporary}"), b""),
            (format!("cache/blobs/{temporary}"), b"orig"),
            ("cache/last-runs/none".into(), run.as_bytes()),
            ("cache/last-runs/0123456789abcdef".into(), run.as_bytes()),
            (format!("cache/line-index-v1/{a}"), index.as_bytes()),
            // Damaged, but still an artifact by how it begins.
            (
                format!("cache/artifacts/{c}"),
                br#"{"schema_version":2,"sna"#,
            ),
        ] {
            let path = home.path(&path);
            write_aged(&path, bytes);
            ours.push(path);
        }
        home.clean(automatic);
        let left: Vec<_> = ours.iter().filter(|path| path.exists()).collect();
        assert!(left.is_empty(), "automatic={automatic}: {left:#?}");
    }
}

/// The record of the daily cleanup is overwritten only when it is one.
#[test]
fn the_daily_cleanup_never_overwrites_a_file_it_did_not_write() {
    let home = Home::new();
    let stamp = home.path("cache/last-clean");
    write_aged(&stamp, b"my notes on cleaning\n");
    home.run(&["compress"], "small\n");
    assert_eq!(fs::read(&stamp).unwrap(), b"my notes on cleaning\n");
    // One it wrote is.
    write_aged(
        &stamp,
        br#"{"removed_items":1,"removed_bytes":2,"kept_bytes":3,"corrupt":0}"#,
    );
    home.run(&["compress"], "small\n");
    let report: Value = serde_json::from_slice(&fs::read(&stamp).unwrap()).unwrap();
    assert_eq!(report["removed_items"], 0);
}

/// Neither is a file of the name the passes keep what they read under.
#[test]
fn the_daily_cleanup_leaves_a_foreign_file_of_its_index_name() {
    let home = Home::new();
    let index = home.path("cache/clean-index");
    let store = Store::open(Some(home.path("cache"))).unwrap();
    let old = store.put("blob", b"old\n").unwrap();
    for mine in [&b"my index\n"[..], br#"{"artifacts":{}}"#] {
        write_aged(&index, mine);
        age(&home.path(&format!("cache/blobs/{}", &old[5..])));
        home.clean(true);
        assert_eq!(fs::read(&index).unwrap(), mine);
        assert!(store.get(&old).is_err(), "cleaned without it");
        store.put("blob", b"old\n").unwrap();
    }
}

/// One of its own that a full disk cut short starts over.
#[test]
fn the_daily_cleanup_repairs_a_truncated_index() {
    let home = Home::new();
    let index = home.path("cache/clean-index");
    let store = Store::open(Some(home.path("cache"))).unwrap();
    store.put_json(&json!({"schema_version":1,"scan_complete":true,"examined":0,"skipped":{},"notes":[],"snapshots":[],"records":[]})).unwrap();
    home.clean(true);
    let whole = fs::read(&index).unwrap();
    for cut in [0, 20, whole.len() - 1] {
        write_aged(&index, &whole[..cut]);
        home.clean(true);
        assert_eq!(fs::read(&index).unwrap(), whole, "cut at {cut}");
    }
}

/// One whose bytes changed on the disk is not believed: what it says no view
/// names is removed.
#[test]
fn the_daily_cleanup_does_not_trust_a_damaged_index() {
    let home = Home::new();
    let index = home.path("cache/clean-index");
    let store = Store::open(Some(home.path("cache"))).unwrap();
    let named = store.put("blob", b"named by a view\n").unwrap();
    let view = json!({"schema_version":1,"scan_complete":true,"examined":0,"skipped":{},"notes":[],
        "snapshots":[{"source":"f","blob":named,"bytes":16}],"records":[]});
    store.put_json(&view).unwrap();
    home.clean(true);
    let whole = fs::read_to_string(&index).unwrap();
    let other = if named.ends_with('0') { "1" } else { "0" };
    let damaged = whole.replace(&named, &(named[..named.len() - 1].to_owned() + other));
    assert_ne!(whole, damaged);
    fs::write(&index, damaged).unwrap();
    let original = home.path(&format!("cache/blobs/{}", &named[5..]));
    age(&original);
    home.clean(true);
    assert!(original.exists(), "a view still names it");
    assert_eq!(fs::read_to_string(&index).unwrap(), whole);
}

/// A view in use is read by one daily pass and not again: the second here
/// could not read it, and still knows which originals it names.
#[cfg(unix)]
#[test]
fn the_daily_cleanup_reads_a_view_once() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let store = Store::open(Some(home.path("cache"))).unwrap();
    let item = |id: &str| {
        let (kind, hash) = id.split_once(':').unwrap();
        home.path(&format!("cache/{kind}s/{hash}"))
    };
    let named = store.put("blob", b"named by a view\n").unwrap();
    let view = json!({"schema_version":1,"scan_complete":true,"examined":0,"skipped":{},"notes":[],
        "snapshots":[{"source":"f","blob":named,"bytes":16}],"records":[]});
    let view = store.put_json(&view).unwrap();
    age(&item(&named));
    home.clean(true);
    let unnamed = store.put("blob", b"named by none\n").unwrap();
    age(&item(&unnamed));
    fs::set_permissions(item(&view), fs::Permissions::from_mode(0o000)).unwrap();
    home.clean(true);
    fs::set_permissions(item(&view), fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!item(&unnamed).exists(), "the view was read again");
    assert!(item(&named).exists() && item(&view).exists());
}

/// A folder of the cache that is a link leads out of it: the daily cleanup
/// goes nowhere, as `scopelet clean` refuses to.
#[cfg(unix)]
#[test]
fn the_daily_cleanup_never_follows_a_linked_folder() {
    let bytes = b"kept elsewhere\n";
    let run = format!(r#"{{"artifact":"artifact:{}","at":1}}"#, "a".repeat(64));
    for (folder, name, bytes) in [
        ("blobs", digest(bytes), &bytes[..]),
        ("artifacts", digest(bytes), &bytes[..]),
        ("last-runs", "none".to_owned(), run.as_bytes()),
    ] {
        let home = Home::new();
        let outside = home.path(&format!("outside/{name}"));
        write_aged(&outside, bytes);
        let linked = home.path(&format!("cache/{folder}"));
        let _ = fs::remove_dir_all(&linked);
        std::os::unix::fs::symlink(outside.parent().unwrap(), &linked).unwrap();
        home.clean(true);
        assert!(outside.exists(), "removed through {folder}");
    }
}

/// What a damaged original held cannot be told from a user's file.
#[test]
fn a_damaged_original_is_kept_and_does_not_stop_the_cleanup() {
    let home = Home::new();
    let store = Store::open(Some(home.path("cache"))).unwrap();
    let id = store.put("blob", b"an original\n").unwrap();
    let damaged = home.path(&format!("cache/blobs/{}", &id[5..]));
    fs::write(&damaged, b"an orig").unwrap();
    age(&damaged);
    let other = store.put("blob", b"another\n").unwrap();
    let other = home.path(&format!("cache/blobs/{}", &other[5..]));
    age(&other);
    let report: Value =
        serde_json::from_slice(&home.run(&["clean", "--max-size", "0"], "")).unwrap();
    assert!(damaged.exists() && !other.exists());
    assert_eq!(report["removed_items"], 1, "{report}");
    assert_eq!(report["kept_bytes"], 7, "{report}");
    // Stored again, it is repaired, then goes like any other.
    assert_eq!(store.put("blob", b"an original\n").unwrap(), id);
    age(&damaged);
    home.run(&["clean", "--older-days", "30"], "");
    assert!(!damaged.exists());
}

/// An old view that cannot be read (written as another user) stays, and so does
/// every original, since those it names are unknown.
#[cfg(unix)]
#[test]
fn an_old_view_that_cannot_be_read_keeps_its_original() {
    use std::os::unix::fs::PermissionsExt;
    for automatic in [false, true] {
        let home = Home::new();
        let store = Store::open(Some(home.path("cache"))).unwrap();
        let item = |id: &str| {
            let (kind, hash) = id.split_once(':').unwrap();
            home.path(&format!("cache/{kind}s/{hash}"))
        };
        let named = store.put("blob", b"named by a view\n").unwrap();
        let view = json!({"schema_version":1,"scan_complete":true,"examined":0,"skipped":{},"notes":[],
            "snapshots":[{"source":"f","blob":named,"bytes":16}],"records":[]});
        let view = store.put_json(&view).unwrap();
        age(&item(&named));
        age(&item(&view));
        fs::set_permissions(item(&view), fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(item(&view)).is_ok() {
            return; // root reads everything
        }
        home.clean(automatic);
        assert!(item(&view).exists() && item(&named).exists());
        // Readable again, it is old like any other.
        fs::set_permissions(item(&view), fs::Permissions::from_mode(0o600)).unwrap();
        home.clean(automatic);
        assert!(!item(&view).exists() && !item(&named).exists());
    }
}

/// Other processes write while a cleanup lists: their temporaries are renamed
/// into place, or their items removed, before it looks at them.
#[test]
fn a_cleanup_beside_other_processes_does_not_fail() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let home = Home::new();
    let cache = home.path("cache");
    for i in 0..300 {
        fs::write(cache.join(format!("blobs/{i:064x}")), b"not ours").unwrap();
    }
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for folder in ["blobs", "artifacts", ".", "line-index-v1", "last-runs"] {
            let (folder, stop) = (cache.join(folder), &stop);
            fs::create_dir_all(&folder).unwrap();
            scope.spawn(move || {
                let mut i = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    i += 1;
                    let temporary = folder.join(format!(".scopelet-write-{i:012}"));
                    fs::write(&temporary, b"x").unwrap();
                    let _ = fs::rename(&temporary, folder.join("0123456789abcdef"));
                    let _ = fs::remove_file(folder.join("0123456789abcdef"));
                }
            });
        }
        let store = Store::open(Some(cache.clone())).unwrap();
        let failed: Vec<String> = (0..300)
            .filter_map(|_| store.clean_with(30, None).err())
            .map(|error| format!("{error:#}"))
            .collect();
        stop.store(true, Ordering::Relaxed);
        assert!(failed.is_empty(), "{} failed: {}", failed.len(), failed[0]);
    });
}
