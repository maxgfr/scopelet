use assert_cmd::Command;
use scopelet::{compress, store::Store};
use serde_json::{Value, json};
use std::fs;

fn cli(dir: &std::path::Path) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("scopelet"));
    command
        .env("SCOPELET_CONFIG_DIR", dir.join("config"))
        .env("SCOPELET_CACHE_DIR", dir.join("cache"))
        .env("CODEX_HOME", dir.join("codex"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("OPENCODE_CONFIG_DIR", dir.join("opencode"));
    command
}

/// The automatic view of `raw` at `budget`, stored under `dir/cache`.
fn automatic(raw: &[u8], dir: &std::path::Path, budget: usize) -> Vec<u8> {
    compress::automatic_decision(raw, Some(dir.join("cache")), None, Some(budget))
        .map(|(view, _)| view)
        .unwrap()
        .into_owned()
}

/// The 12 hex characters a view's header shows.
fn view_id(text: &str) -> &str {
    text.strip_prefix("[scopelet v5 ")
        .and_then(|rest| rest.get(..12))
        .unwrap_or_else(|| panic!("no view header: {text}"))
}

#[test]
fn compression_keeps_middle_error_and_shows_crlf_lines_clean() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().join("cache"))).unwrap();
    let raw = format!(
        "{}AssertionError: expected 9007199254740993, got 0\r\n{}",
        "working\r\n".repeat(500),
        "working\r\n".repeat(500)
    );
    let text = String::from_utf8(automatic(raw.as_bytes(), dir.path(), 4096)).unwrap();
    assert!(text.contains("AssertionError: expected 9007199254740993, got 0\n"));
    assert!(!text.contains('\r'), "{text}");
    assert!(
        text.contains("\n1 repeat=1000 last=1001 working\n"),
        "{text}"
    );
    let artifact = store.resolve(view_id(&text)).unwrap();
    let data: Value = serde_json::from_slice(&store.get(&artifact).unwrap()).unwrap();
    assert_eq!(
        store
            .get(data["snapshots"][0]["blob"].as_str().unwrap())
            .unwrap(),
        raw.as_bytes()
    );
}
#[test]
fn small_binary_and_already_persisted_outputs_stay_exact() {
    let dir = tempfile::tempdir().unwrap();
    for bytes in [
        b"hello\r\n".to_vec(),
        vec![255; 5000],
        format!("<persisted-output>{}", "a".repeat(5000)).into_bytes(),
    ] {
        assert_eq!(automatic(&bytes, dir.path(), 4096), bytes);
    }
}
#[test]
fn structured_selection_keeps_whole_records_and_marks_omissions() {
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<_> = (0..100)
        .map(|i| json!({"id":i,"value":format!("{}{i}", "x".repeat(100)),"state":if i==50 {"failed"} else {"ok"}}))
        .collect();
    let raw = serde_json::to_vec(&rows).unwrap();
    let text = String::from_utf8(automatic(&raw, dir.path(), 4096)).unwrap();
    assert!(text.contains(" omitted="), "{text}");
    assert!(
        text.lines()
            .nth(1)
            .unwrap()
            .starts_with("table id,state,value rows="),
        "{text}"
    );
    let shown: Vec<Value> = text
        .lines()
        .skip(2)
        .map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            json!({"id": cells[0].parse::<u64>().unwrap(), "state": cells[1], "value": cells[2]})
        })
        .collect();
    assert!(shown.contains(&rows[50]), "{text}");
    for row in &shown {
        assert!(rows.contains(row), "{row}");
    }
}
#[test]
fn auto_runs_once_preserves_streams_status_and_survives_bad_cache() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    fs::write(dir.path().join("cache"), b"not a directory").unwrap();
    let script = format!(
        "printf x >> '{}'; printf 'out\\r\\n'; printf 'err\\n' >&2; exit 7",
        marker.display()
    );
    let out = cli(dir.path())
        .args(["run", "--auto", "--", "sh", "-c", &script])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(out.stdout, b"out\r\n");
    assert_eq!(out.stderr, b"err\n");
    assert_eq!(fs::read(marker).unwrap(), b"x");
}
#[test]
fn install_preserves_other_hooks_is_idempotent_and_uninstall_removes_only_ours() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("codex")).unwrap();
    let path = dir.path().join("codex/hooks.json");
    let other = json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"other-policy"}]}]},"custom":7});
    fs::write(&path, serde_json::to_vec(&other).unwrap()).unwrap();
    cli(dir.path())
        .args(["install", "--agent", "codex"])
        .assert()
        .success();
    let installed = fs::read(&path).unwrap();
    cli(dir.path())
        .args(["install", "--agent", "codex"])
        .assert()
        .success();
    assert_eq!(fs::read(&path).unwrap(), installed);
    let value: Value = serde_json::from_slice(&installed).unwrap();
    assert_eq!(
        value["hooks"]["PreToolUse"][0],
        other["hooks"]["PreToolUse"][0]
    );
    cli(dir.path())
        .args(["uninstall", "--agent", "codex"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(value, other);
}
/// An empty variable is an unset one, and a relative XDG directory is ignored,
/// as the specification says; any other relative directory is made absolute. A
/// hook written with a relative path fails in every other folder.
#[test]
fn hooks_are_installed_with_absolute_paths_whatever_the_environment_holds() {
    for (xdg, config, codex, expected) in [
        ("", None, "", (".config/scopelet", ".codex")),
        ("relative", None, "", (".config/scopelet", ".codex")),
        ("", Some(""), "", (".config/scopelet", ".codex")),
        ("", Some("mine"), "theirs", ("work/mine", "work/theirs")),
    ] {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let work = home.join("work");
        fs::create_dir(&work).unwrap();
        let mut command = Command::new(assert_cmd::cargo::cargo_bin!("scopelet"));
        command
            .current_dir(&work)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", xdg)
            .env("XDG_CACHE_HOME", xdg)
            .env("CODEX_HOME", codex)
            .env_remove("SCOPELET_CACHE_DIR")
            .env_remove("SCOPELET_CONFIG_DIR");
        if let Some(config) = config {
            command.env("SCOPELET_CONFIG_DIR", config);
        }
        let output = command
            .args(["install", "--agent", "codex"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let hooks = fs::read_to_string(home.join(expected.1).join("hooks.json")).unwrap();
        let config = home.join(expected.0);
        assert!(
            hooks.contains(&format!("SCOPELET_CONFIG_DIR='{}' ", config.display())),
            "{hooks}"
        );
        assert!(config.join("bin/scopelet").is_file());
    }
}

/// Installing edits the user's own settings file: its keys stay in the order
/// they were written, at every depth, and a round trip gives the file back
/// byte for byte. They were once all sorted alphabetically.
#[test]
fn install_keeps_the_order_of_the_keys_it_did_not_write() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("claude")).unwrap();
    let path = dir.path().join("claude/settings.json");
    let original = r#"{
  "theme": "dark",
  "permissions": {
    "deny": [
      "Bash(rm:*)"
    ],
    "allow": [
      "Bash(ls:*)"
    ],
    "additionalDirectories": []
  },
  "env": {
    "ZED": "1",
    "ALPHA": "2"
  },
  "hooks": {
    "Stop": [
      {
        "matcher": "",
        "hooks": [
          {
            "type": "command",
            "command": "notify-done",
            "timeout": 3
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "audit-log"
          }
        ],
        "matcher": "Write"
      }
    ]
  },
  "model": "opus",
  "cleanupPeriodDays": 30.0,
  "statusLine": {}
}
"#;
    fs::write(&path, original).unwrap();
    cli(dir.path())
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    let installed = fs::read_to_string(&path).unwrap();
    let ordered = |needles: &[&str]| {
        let at: Vec<usize> = needles
            .iter()
            .map(|needle| {
                installed
                    .find(needle)
                    .unwrap_or_else(|| panic!("{needle} in {installed}"))
            })
            .collect();
        assert!(
            at.windows(2).all(|w| w[0] < w[1]),
            "{needles:?}: {installed}"
        );
    };
    ordered(&[
        "\n  \"theme\":",
        "\n  \"permissions\":",
        "\n  \"env\":",
        "\n  \"hooks\":",
        "\n  \"model\":",
        "\n  \"cleanupPeriodDays\":",
        "\n  \"statusLine\":",
    ]);
    ordered(&["\"deny\":", "\"allow\":", "\"additionalDirectories\":"]);
    ordered(&["\"ZED\":", "\"ALPHA\":"]);
    // The user's events first, then the ones this install added.
    ordered(&["\"Stop\":", "\"PostToolUse\":", "\"SessionStart\":"]);
    ordered(&[
        "\"matcher\": \"\"",
        "\"type\": \"command\",\n            \"command\": \"notify-done\",\n            \"timeout\": 3",
        "\"command\": \"audit-log\"",
        "\"matcher\": \"Write\"",
    ]);
    assert!(
        installed.contains("\"cleanupPeriodDays\": 30.0"),
        "{installed}"
    );
    assert!(installed.ends_with("}\n"), "{installed:?}");
    let value: Value = serde_json::from_str(&installed).unwrap();
    assert_eq!(value["hooks"]["PostToolUse"].as_array().unwrap().len(), 2);
    cli(dir.path())
        .args(["uninstall", "--agent", "claude"])
        .assert()
        .success();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

/// A reinstall under another configuration directory or binary path replaces
/// the hook entries the earlier install wrote instead of adding a second set,
/// and uninstall removes them all. A hook that merely runs something named
/// scopelet stays.
#[test]
fn reinstalling_elsewhere_replaces_the_earlier_scopelet_hooks() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("claude")).unwrap();
    let path = dir.path().join("claude/settings.json");
    let mine = json!({"hooks":{"PostToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"/opt/tools/scopelet hook claude"}]}]}});
    fs::write(&path, serde_json::to_vec(&mine).unwrap()).unwrap();
    let elsewhere = dir.path().join("config two");
    let groups = |event: &str| -> Vec<String> {
        let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["hooks"][event]
            .as_array()
            .map(|groups| {
                groups
                    .iter()
                    .map(|g| g["hooks"][0]["command"].as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    cli(dir.path())
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    assert_eq!(groups("SessionStart").len(), 1);
    cli(dir.path())
        .env("SCOPELET_CONFIG_DIR", &elsewhere)
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    for event in ["SessionStart", "UserPromptSubmit", "SubagentStart"] {
        let commands = groups(event);
        assert_eq!(commands.len(), 1, "{event}: {commands:?}");
        assert!(commands[0].contains("config two"), "{event}: {commands:?}");
    }
    let post = groups("PostToolUse");
    assert_eq!(post.len(), 2, "{post:?}");
    assert_eq!(post[0], "/opt/tools/scopelet hook claude");
    // The first directory's uninstall removes the second's entries too.
    cli(dir.path())
        .args(["uninstall", "--agent", "claude"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(value, mine);
}

/// A settings file, or the directory holding it, kept in a dotfiles
/// repository is a link. Installing edits the file it leads to and leaves
/// the link in place; it once refused with "directory is a symlink".
#[cfg(unix)]
#[test]
fn install_follows_a_linked_settings_file_or_directory() {
    use std::os::unix::fs::symlink;
    let original = "{\n  \"theme\": \"dark\"\n}\n";
    for linked_directory in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles/claude");
        fs::create_dir_all(&dotfiles).unwrap();
        fs::write(dotfiles.join("settings.json"), original).unwrap();
        let named = dir.path().join("claude");
        if linked_directory {
            symlink(&dotfiles, &named).unwrap();
        } else {
            fs::create_dir(&named).unwrap();
            symlink(dotfiles.join("settings.json"), named.join("settings.json")).unwrap();
        }
        let out = cli(dir.path())
            .args(["install", "--agent", "claude"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{linked_directory}: {out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            report["files"][0].as_str().unwrap(),
            named.join("settings.json").to_str().unwrap()
        );
        let written: Value =
            serde_json::from_slice(&fs::read(dotfiles.join("settings.json")).unwrap()).unwrap();
        assert!(written["hooks"]["PostToolUse"].is_array(), "{written}");
        assert_eq!(written["theme"], "dark");
        let link = if linked_directory {
            named.clone()
        } else {
            named.join("settings.json")
        };
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let doctor = cli(dir.path()).arg("doctor").output().unwrap();
        let status: Value = serde_json::from_slice(&doctor.stdout).unwrap();
        assert_eq!(
            status["integration"]["hosts"][0]["hooks_configured"], true,
            "{status}"
        );
        cli(dir.path())
            .args(["uninstall", "--agent", "claude"])
            .assert()
            .success();
        assert_eq!(
            fs::read_to_string(dotfiles.join("settings.json")).unwrap(),
            original
        );
    }
}

/// A linked OpenCode plugin file: uninstall removes the link and leaves what
/// it pointed at, install writes the plugin in its place. It once deleted the
/// target, left a dangling link and refused the next install.
#[cfg(unix)]
#[test]
fn a_linked_opencode_plugin_survives_uninstall_and_reinstall() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let plugins = dir.path().join("opencode/plugins");
    fs::create_dir_all(&plugins).unwrap();
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    let kept = dir.path().join("dotfiles-scopelet.js");
    fs::rename(plugins.join("scopelet.js"), &kept).unwrap();
    symlink(&kept, plugins.join("scopelet.js")).unwrap();
    let rendered = fs::read(&kept).unwrap();
    cli(dir.path())
        .args(["uninstall", "--agent", "opencode"])
        .assert()
        .success();
    assert!(fs::symlink_metadata(plugins.join("scopelet.js")).is_err());
    assert_eq!(fs::read(&kept).unwrap(), rendered);
    // A link to an outdated copy: the plugin replaces the link, the copy
    // stays as it was.
    let outdated = b"// ScopeletPlugin from an earlier release\n";
    fs::write(&kept, outdated).unwrap();
    symlink(&kept, plugins.join("scopelet.js")).unwrap();
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    assert!(
        !fs::symlink_metadata(plugins.join("scopelet.js"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(plugins.join("scopelet.js")).unwrap(), rendered);
    assert_eq!(fs::read(&kept).unwrap(), outdated);
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
}

/// OpenCode's `plugins` directory kept in dotfiles as a link: the legacy
/// `plugin/scopelet.js` beside it in OpenCode's own directory is still
/// removed, so the hooks do not run twice.
#[cfg(unix)]
#[test]
fn the_legacy_plugin_is_removed_when_the_plugins_directory_is_a_link() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let opencode = dir.path().join("opencode");
    fs::create_dir_all(opencode.join("plugin")).unwrap();
    fs::create_dir_all(dir.path().join("dotfiles/plugins")).unwrap();
    symlink(
        dir.path().join("dotfiles/plugins"),
        opencode.join("plugins"),
    )
    .unwrap();
    fs::write(
        opencode.join("plugin/scopelet.js"),
        "// ScopeletPlugin legacy\n",
    )
    .unwrap();
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    assert!(!opencode.join("plugin/scopelet.js").exists());
    assert!(dir.path().join("dotfiles/plugins/scopelet.js").is_file());
}

/// A host file that would be refused stops the install before any host is
/// written, so `--agent all` never leaves some hosts installed.
#[test]
fn a_refused_host_file_leaves_every_host_untouched() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("opencode/plugins")).unwrap();
    fs::write(
        dir.path().join("opencode/plugins/scopelet.js"),
        "// someone else's plugin\n",
    )
    .unwrap();
    let out = cli(dir.path())
        .args(["install", "--agent", "all"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a Scopelet plugin"));
    assert!(!dir.path().join("claude/settings.json").exists());
    assert!(!dir.path().join("codex/hooks.json").exists());
    fs::create_dir_all(dir.path().join("codex")).unwrap();
    fs::write(dir.path().join("codex/hooks.json"), "{not json").unwrap();
    fs::remove_file(dir.path().join("opencode/plugins/scopelet.js")).unwrap();
    let out = cli(dir.path())
        .args(["install", "--agent", "all"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(!dir.path().join("claude/settings.json").exists());
    assert!(!dir.path().join("opencode/plugins/scopelet.js").exists());
}

/// An event Scopelet does not install is someone else's: its shape does not
/// matter. A settings file with an object under a custom event was refused
/// for install and uninstall alike.
#[test]
fn another_tools_hook_event_of_any_shape_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("claude")).unwrap();
    let path = dir.path().join("claude/settings.json");
    let custom = json!({"hooks":{"Custom":{"x":1}}});
    fs::write(&path, serde_json::to_vec(&custom).unwrap()).unwrap();
    for action in ["install", "uninstall"] {
        let out = cli(dir.path())
            .args([action, "--agent", "claude"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{action}: {out:?}");
    }
    let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(value, custom);
    // One Scopelet edits must still be an array.
    fs::write(&path, r#"{"hooks":{"PostToolUse":{"x":1}}}"#).unwrap();
    assert!(
        !cli(dir.path())
            .args(["install", "--agent", "claude"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

/// A link that leads nowhere, at a host's file or its directory, is refused
/// before anything is written: no host, and not the pinned binary.
#[cfg(unix)]
#[test]
fn a_dangling_link_is_refused_before_anything_is_written() {
    use std::os::unix::fs::symlink;
    for broken in ["codex/hooks.json", "opencode/plugins"] {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("codex")).unwrap();
        fs::create_dir_all(dir.path().join("opencode")).unwrap();
        symlink(dir.path().join("nowhere"), dir.path().join(broken)).unwrap();
        let out = cli(dir.path())
            .args(["install", "--agent", "all"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{broken}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("symlink"),
            "{out:?}"
        );
        assert!(
            !dir.path().join("claude/settings.json").exists(),
            "{broken}"
        );
        assert!(!dir.path().join("config/bin/scopelet").exists(), "{broken}");
    }
    // An invalid file is refused before the binary is copied too.
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("codex")).unwrap();
    fs::write(dir.path().join("codex/hooks.json"), "{not json").unwrap();
    assert!(
        !cli(dir.path())
            .args(["install", "--agent", "all"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!dir.path().join("config/bin/scopelet").exists());
}

/// A link that leads nowhere at one host stops an install, which would have
/// to write through it, but not an uninstall, which removes the hooks of
/// every other host and has nothing to write there.
#[cfg(unix)]
#[test]
fn a_dangling_link_does_not_block_uninstalling_the_other_hosts() {
    use std::os::unix::fs::symlink;
    for broken in ["codex/hooks.json", "codex", "opencode/plugins", "opencode"] {
        let dir = tempfile::tempdir().unwrap();
        cli(dir.path())
            .args(["install", "--agent", "all"])
            .assert()
            .success();
        let target = dir.path().join(broken);
        if target.is_dir() {
            fs::remove_dir_all(&target).unwrap();
        } else {
            fs::remove_file(&target).unwrap();
        }
        symlink(dir.path().join("nowhere"), &target).unwrap();
        let out = cli(dir.path())
            .args(["uninstall", "--agent", "all"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{broken}: {out:?}");
        let settings: Value =
            serde_json::from_slice(&fs::read(dir.path().join("claude/settings.json")).unwrap())
                .unwrap();
        assert!(settings.get("hooks").is_none(), "{broken}: {settings}");
        if broken.starts_with("codex") {
            // OpenCode's plugin, reachable, was removed too.
            assert!(
                !dir.path().join("opencode/plugins/scopelet.js").exists(),
                "{broken}"
            );
        }
    }
}

/// A link that leads nowhere further up, at a configuration directory that
/// does not exist yet, is refused before anything is written too.
#[cfg(unix)]
#[test]
fn a_dangling_link_higher_up_is_refused_before_anything_is_written() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    symlink(dir.path().join("nowhere"), dir.path().join("opencode")).unwrap();
    let out = cli(dir.path())
        .args(["install", "--agent", "all"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("symlink"),
        "{out:?}"
    );
    assert!(!dir.path().join("claude/settings.json").exists());
    assert!(!dir.path().join("codex/hooks.json").exists());
    assert!(!dir.path().join("config/bin/scopelet").exists());
}

/// A plugin file linked across the legacy and current directories is still
/// two copies: the legacy one goes, on install as on uninstall.
#[cfg(unix)]
#[test]
fn a_legacy_plugin_linked_file_by_file_is_still_cleaned_away() {
    use std::os::unix::fs::symlink;
    let marker = "// ScopeletPlugin legacy\n";
    // The current file a link to the legacy one, then the other way round.
    for current_links_to_legacy in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let opencode = dir.path().join("opencode");
        fs::create_dir_all(opencode.join("plugin")).unwrap();
        fs::create_dir_all(opencode.join("plugins")).unwrap();
        if current_links_to_legacy {
            fs::write(opencode.join("plugin/scopelet.js"), marker).unwrap();
            symlink(
                opencode.join("plugin/scopelet.js"),
                opencode.join("plugins/scopelet.js"),
            )
            .unwrap();
        } else {
            fs::write(opencode.join("plugins/scopelet.js"), marker).unwrap();
            symlink(
                "../plugins/scopelet.js",
                opencode.join("plugin/scopelet.js"),
            )
            .unwrap();
        }
        cli(dir.path())
            .args(["install", "--agent", "opencode"])
            .assert()
            .success();
        assert!(
            fs::symlink_metadata(opencode.join("plugin/scopelet.js")).is_err(),
            "legacy kept ({current_links_to_legacy})"
        );
        assert!(opencode.join("plugins/scopelet.js").is_file());
    }
}

/// The current plugin a link to a legacy copy that already holds what this
/// install writes: removing the legacy copy must not leave the link dangling
/// and the install claiming success.
#[cfg(unix)]
#[test]
fn a_current_plugin_linked_to_an_identical_legacy_copy_is_rewritten() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let opencode = dir.path().join("opencode");
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    fs::create_dir_all(opencode.join("plugin")).unwrap();
    fs::rename(
        opencode.join("plugins/scopelet.js"),
        opencode.join("plugin/scopelet.js"),
    )
    .unwrap();
    let rendered = fs::read(opencode.join("plugin/scopelet.js")).unwrap();
    symlink(
        "../plugin/scopelet.js",
        opencode.join("plugins/scopelet.js"),
    )
    .unwrap();
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    assert!(fs::symlink_metadata(opencode.join("plugin/scopelet.js")).is_err());
    assert!(
        !fs::symlink_metadata(opencode.join("plugins/scopelet.js"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read(opencode.join("plugins/scopelet.js")).unwrap(),
        rendered
    );
}

/// The same layout uninstalled: the legacy copy and the link to it both go,
/// so no dangling plugin link is left behind.
#[cfg(unix)]
#[test]
fn uninstall_removes_a_plugin_link_to_the_legacy_copy() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let opencode = dir.path().join("opencode");
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    fs::create_dir_all(opencode.join("plugin")).unwrap();
    fs::rename(
        opencode.join("plugins/scopelet.js"),
        opencode.join("plugin/scopelet.js"),
    )
    .unwrap();
    symlink(
        "../plugin/scopelet.js",
        opencode.join("plugins/scopelet.js"),
    )
    .unwrap();
    for _ in 0..2 {
        cli(dir.path())
            .args(["uninstall", "--agent", "opencode"])
            .assert()
            .success();
        assert!(fs::symlink_metadata(opencode.join("plugin/scopelet.js")).is_err());
        assert!(fs::symlink_metadata(opencode.join("plugins/scopelet.js")).is_err());
    }
}

/// A backups directory that is a link stops the install before any host is
/// written, not after the first one was.
#[cfg(unix)]
#[test]
fn a_linked_backups_directory_is_refused_before_anything_is_written() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("config")).unwrap();
    fs::create_dir_all(dir.path().join("claude")).unwrap();
    fs::write(
        dir.path().join("claude/settings.json"),
        "{\"theme\": \"dark\"}\n",
    )
    .unwrap();
    symlink(
        dir.path().join("elsewhere"),
        dir.path().join("config/backups"),
    )
    .unwrap();
    let out = cli(dir.path())
        .args(["install", "--agent", "all"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("claude/settings.json")).unwrap(),
        "{\"theme\": \"dark\"}\n"
    );
}

/// `plugin` linked to `plugins`: the legacy cleanup must not delete the
/// plugin it just installed.
#[cfg(unix)]
#[test]
fn a_legacy_plugin_directory_linked_to_plugins_is_not_cleaned_away() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let opencode = dir.path().join("opencode");
    fs::create_dir_all(opencode.join("plugins")).unwrap();
    symlink(opencode.join("plugins"), opencode.join("plugin")).unwrap();
    for _ in 0..2 {
        cli(dir.path())
            .args(["install", "--agent", "opencode"])
            .assert()
            .success();
        assert!(opencode.join("plugins/scopelet.js").is_file());
    }
    cli(dir.path())
        .args(["uninstall", "--agent", "opencode"])
        .assert()
        .success();
    assert!(!opencode.join("plugins/scopelet.js").exists());
}

#[test]
fn uninstall_reports_its_own_note_for_every_host() {
    let dir = tempfile::tempdir().unwrap();
    let report = |args: &[&str]| -> Value {
        let out = cli(dir.path()).args(args).output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };
    for agent in ["claude", "codex", "opencode", "all"] {
        let installed = report(&["install", "--agent", agent]);
        assert_eq!(installed["installed"], true);
        assert!(
            installed["note"]
                .as_str()
                .unwrap()
                .contains("after installation")
        );
        let removed = report(&["uninstall", "--agent", agent]);
        assert_eq!(removed["installed"], false);
        let note = removed["note"].as_str().unwrap();
        assert!(
            !note.contains("installation") && !note.contains("/hooks"),
            "{agent}: {note}"
        );
        assert!(
            note.contains("stop running the removed hooks"),
            "{agent}: {note}"
        );
    }
}
fn hook(dir: &std::path::Path, agent: &str, event: Value) -> Value {
    let result = cli(dir)
        .args(["hook", agent])
        .write_stdin(event.to_string())
        .output()
        .unwrap();
    assert!(result.status.success());
    serde_json::from_slice(&result.stdout).unwrap()
}
#[test]
fn codex_rewrites_only_simple_commands_and_off_disables_it() {
    let dir = tempfile::tempdir().unwrap();
    let event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"python3 checks.py","description":"test","timeout":1000},"permission_mode":"default"});
    let value = hook(dir.path(), "codex", event.clone());
    let input = &value["hookSpecificOutput"]["updatedInput"];
    assert!(input["command"].as_str().unwrap().contains("run --auto"));
    assert_eq!(input["timeout"], 1000);
    assert_eq!(input["description"], "test");
    assert!(
        value["hookSpecificOutput"]
            .get("updatedPermissions")
            .is_none()
    );
    for command in [
        "echo x | cat",
        "python3 checks.py; touch x",
        "cat $(secret)",
        "scopelet run -- cargo test",
        "rtk cargo test",
        "npm test -- --watch",
        "python3 -c 'print(1)'",
        "cat *.rs",
    ] {
        let mut event = event.clone();
        event["tool_input"]["command"] = json!(command);
        assert_eq!(hook(dir.path(), "codex", event), json!({}));
    }
    cli(dir.path()).args(["mode", "off"]).assert().success();
    assert_eq!(hook(dir.path(), "codex", event), json!({}));
}
/// The rewritten line runs in another shell than the host's: what that shell
/// would do otherwise there is left to the host.
#[test]
fn codex_leaves_what_depends_on_the_hosts_shell() {
    let dir = tempfile::tempdir().unwrap();
    let wraps = |command: &str, env: &[(&str, &str)]| {
        let event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":command}});
        let output = cli(dir.path())
            .env_remove("CDPATH")
            .env_remove("SHELLOPTS")
            .envs(env.iter().copied())
            .args(["hook", "codex"])
            .write_stdin(event.to_string())
            .output()
            .unwrap();
        output.stdout != b"{}\n"
    };
    let piped = "python3 verify.py | sort";
    assert!(wraps(piped, &[]));
    assert!(wraps(&format!("python3 a.py && {piped}"), &[]));
    assert!(!wraps(&format!("{piped} && python3 package.py"), &[]));
    assert!(!wraps(piped, &[("SHELLOPTS", "braceexpand:pipefail")]));
    let shared = [("CDPATH", "/shared")];
    assert!(wraps("cd service && python3 check.py", &[]));
    assert!(!wraps("cd service && python3 check.py", &shared));
    for place in ["./service", "../service", "/service", ".."] {
        let command = format!("cd {place} && python3 check.py");
        assert!(wraps(&command, &shared), "{command}");
    }
}

/// A plugin that imports Scopelet's is its author's: it is neither replaced nor
/// removed.
#[test]
fn a_plugin_that_only_names_scopelet_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = dir.path().join("opencode/plugins/scopelet.js");
    let mine = "import ScopeletPlugin from \"../vendor/scopelet.js\";\nexport default { ...ScopeletPlugin };\n";
    fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    fs::write(&plugin, mine).unwrap();
    let run = |args: &[&str]| cli(dir.path()).args(args).output().unwrap();
    for command in ["install", "uninstall"] {
        let output = run(&[command, "--agent", "opencode"]);
        assert!(!output.status.success(), "{command}");
        assert_eq!(fs::read_to_string(&plugin).unwrap(), mine, "{command}");
    }
}

/// After a compaction the hook could not record, what the conversation was
/// shown before may be gone from it: no output is a repeat.
#[cfg(unix)]
#[test]
fn an_unwritable_state_calls_no_output_a_repeat() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let raw = "finished job\n".repeat(800);
    let show = || {
        let event = json!({"hook_event_name":"PostToolUse","tool_name":"Bash","session_id":"s","tool_input":{"command":"make"},"tool_response":{"stdout":raw,"stderr":"","interrupted":false,"isImage":false}});
        hook(dir.path(), "claude", event).to_string()
    };
    assert!(!show().contains(" repeat: identical"));
    assert!(show().contains(" repeat: identical"));
    let sessions = dir.path().join("config/sessions");
    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o500)).unwrap();
    let compact = json!({"hook_event_name":"SessionStart","session_id":"s","source":"compact"});
    hook(dir.path(), "claude", compact);
    let after = show();
    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(after.contains("repeat=800 finished job"), "{after}");
}

#[test]
fn claude_replacement_preserves_envelope_and_small_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let mut event = json!({"hook_event_name":"PostToolUse","tool_name":"Bash","tool_response":{"stdout":"noise\n".repeat(2000),"stderr":"warning: keep me\n","interrupted":false,"isImage":false,"exit_code":7}});
    let out = hook(dir.path(), "claude", event.clone());
    let replacement = &out["hookSpecificOutput"]["updatedToolOutput"];
    assert_eq!(replacement["stderr"], event["tool_response"]["stderr"]);
    assert_eq!(replacement["exit_code"], 7);
    assert_eq!(replacement["interrupted"], false);
    event["tool_response"]["stdout"] = json!("small\n");
    assert_eq!(hook(dir.path(), "claude", event), json!({}));
}
#[test]
fn claude_persistence_metadata_bypasses_compression_before_preview_rendering() {
    let dir = tempfile::tempdir().unwrap();
    let event = json!({"hook_event_name":"PostToolUse","tool_name":"Bash","tool_response":{"stdout":"noise\n".repeat(2000),"stderr":"","interrupted":false,"isImage":false}});
    for metadata in [
        json!({"persistedOutputPath":"/synthetic/tool-results/checks.txt"}),
        json!({"persistedOutputSize":12000}),
    ] {
        let mut persisted = event.clone();
        persisted["tool_response"]
            .as_object_mut()
            .unwrap()
            .extend(metadata.as_object().unwrap().clone());
        assert_eq!(hook(dir.path(), "claude", persisted), json!({}));
        assert!(!store_opened(dir.path()));
    }
    let mut inline = event;
    inline["tool_response"]["persistedOutputPath"] = json!(null);
    inline["tool_response"]["persistedOutputSize"] = json!(0);
    assert!(
        hook(dir.path(), "claude", inline)["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
            .as_str()
            .unwrap()
            .starts_with("[scopelet v5 ")
    );
}
/// Whether the cache store was opened: only the event journal may be written.
fn store_opened(dir: &std::path::Path) -> bool {
    ["cache/blobs", "cache/artifacts"]
        .iter()
        .any(|d| dir.join(d).exists())
}

#[test]
fn small_automatic_outputs_do_not_open_cache() {
    let dir = tempfile::tempdir().unwrap();
    let event = json!({"hook_event_name":"PostToolUse","tool_name":"Bash","tool_response":{"stdout":"x".repeat(2048),"stderr":"warning\r\n","interrupted":false,"isImage":false}});
    assert_eq!(hook(dir.path(), "claude", event), json!({}));
    assert!(!store_opened(dir.path()));
    cli(dir.path())
        .args([
            "run",
            "--auto",
            "--",
            "sh",
            "-c",
            "printf 'ok\\r\\n'; printf 'warning\\n' >&2; exit 7",
        ])
        .assert()
        .code(7)
        .stdout("ok\r\n")
        .stderr("warning\n");
    assert!(!store_opened(dir.path()));
}
#[test]
fn codex_small_file_reads_stay_native_and_large_reads_are_wrapped() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("small.txt");
    // A file read stays exact up to the file-read profile's threshold.
    let small = scopelet::commands::Profile::FileRead.small();
    fs::write(&file, vec![b'x'; small]).unwrap();
    let mut event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","cwd":dir.path(),"tool_input":{"command":"cat small.txt"}});
    assert_eq!(hook(dir.path(), "codex", event.clone()), json!({}));
    fs::write(&file, vec![b'x'; small + 1]).unwrap();
    assert!(
        hook(dir.path(), "codex", event.clone())["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap()
            .contains("run --auto")
    );
    event["tool_input"]["command"] = json!("cat missing.txt");
    assert_ne!(hook(dir.path(), "codex", event.clone()), json!({}));
    event["tool_input"]["command"] = json!("cat .");
    assert_ne!(hook(dir.path(), "codex", event), json!({}));
}
#[test]
fn context_is_sent_only_at_start_or_mode_change() {
    let dir = tempfile::tempdir().unwrap();
    let event = json!({"hook_event_name":"UserPromptSubmit","session_id":"session-one"});
    assert_ne!(hook(dir.path(), "codex", event.clone()), json!({}));
    assert_eq!(hook(dir.path(), "codex", event.clone()), json!({}));
    cli(dir.path()).args(["mode", "caveman"]).assert().success();
    assert!(
        hook(dir.path(), "codex", event)["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("telegraphic")
    );
}
#[test]
fn query_shortcuts_compute_exact_groups() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    fs::write(
        &path,
        "{\"state\":\"failed\",\"suite\":\"a\"}\n{\"state\":\"ok\",\"suite\":\"b\"}\n",
    )
    .unwrap();
    let out = cli(dir.path())
        .args([
            "query",
            "--file",
            path.to_str().unwrap(),
            "--format",
            "jsonl",
            "--filter",
            "/state",
            "--equals",
            "\"failed\"",
            "--group",
            "/suite",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["records"][0]["value"], json!({"key":"a","count":1}));
}

#[test]
fn factored_json_preserves_every_cell_and_large_number() {
    let dir = tempfile::tempdir().unwrap();
    let rows:Vec<Value>=(0..60).map(|i| serde_json::from_str(&format!(r#"{{"long_identifier_column":{i},"nullable_annotation_column":null,"exact_quantity_column":900719925474099312345}}"#)).unwrap()).collect();
    let raw = serde_json::to_vec(&rows).unwrap();
    let output = String::from_utf8(automatic(&raw, dir.path(), 4096)).unwrap();
    let mut lines = output.lines();
    assert!(lines.next().unwrap().ends_with(" complete]"), "{output}");
    assert_eq!(lines.next(), Some("table long_identifier_column rows=60"));
    assert_eq!(
        lines.next(),
        Some(
            "constant exact_quantity_column=900719925474099312345,nullable_annotation_column=null"
        )
    );
    let ids: Vec<&str> = lines.collect();
    assert_eq!(ids.len(), rows.len());
    for (index, (id, row)) in ids.iter().zip(&rows).enumerate() {
        assert_eq!(id.parse::<usize>().unwrap(), index);
        assert_eq!(row["long_identifier_column"], index);
    }
    assert!(output.contains("900719925474099312345"));
}

#[test]
fn compact_run_respects_minimum_budget_and_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli(dir.path())
        .args([
            "run",
            "--output",
            "compact",
            "--max-bytes",
            "1024",
            "--",
            "sh",
            "-c",
            "echo diagnostic >&2; exit 7",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert!(out.stdout.len() <= 1024);
    assert!(String::from_utf8_lossy(&out.stdout).contains("diagnostic"));
    let event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"python3 checks.py","tty":true}});
    assert_eq!(hook(dir.path(), "codex", event), json!({}));
}

#[test]
fn recognized_and_lists_preserve_short_circuiting_and_status() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("checks.py"),
        "import sys\nprint('failed')\nsys.exit(7)\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("acceptance.py"),
        "from pathlib import Path\nPath('must-not-run').write_text('bad')\n",
    )
    .unwrap();
    let event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"python3 checks.py && python3 acceptance.py"}});
    let result = hook(dir.path(), "codex", event);
    let command = result["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap();
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", command])
        .current_dir(dir.path())
        .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(out.stdout, b"failed\n");
    assert!(!dir.path().join("must-not-run").exists());
    for command in [
        "python3 checks.py && touch marker",
        "python3 checks.py || python3 acceptance.py",
        "python3 checks.py & python3 acceptance.py",
    ] {
        assert_eq!(
            hook(
                dir.path(),
                "codex",
                json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":command}})
            ),
            json!({})
        );
    }
}

#[test]
fn crowded_diagnostics_keep_first_and_final_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let middle = (0..1000)
        .map(|i| format!("error: case {i} failed\n"))
        .collect::<String>();
    let raw = format!("running 1000 tests\n{middle}final status: 1000 failed; exit=7\n");
    let text = String::from_utf8(automatic(raw.as_bytes(), dir.path(), 1024)).unwrap();
    assert!(text.contains("running 1000 tests"));
    assert!(text.contains("final status: 1000 failed; exit=7"));
    assert!(text.contains(" omitted="));
    assert!(text.len() <= 1024);
}

fn opencode_plugin(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("opencode/plugins/scopelet.js")
}
#[test]
fn opencode_install_is_idempotent_reversible_and_never_replaces_a_foreign_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = opencode_plugin(dir.path());
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    let installed = fs::read_to_string(&plugin).unwrap();
    assert!(installed.contains("ScopeletPlugin"));
    assert!(
        installed
            .contains(&serde_json::to_string(&dir.path().join("config/bin/scopelet")).unwrap())
    );
    assert!(!installed.contains("__SCOPELET_"));
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    assert_eq!(fs::read_to_string(&plugin).unwrap(), installed);
    assert!(!dir.path().join("config/backups").exists());
    let doctor = cli(dir.path()).arg("doctor").output().unwrap();
    let health: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    let hosts = health["integration"]["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 3);
    assert_eq!(hosts[2]["host"], "opencode");
    assert_eq!(hosts[2]["hooks_configured"], true);
    cli(dir.path())
        .args(["uninstall", "--agent", "opencode"])
        .assert()
        .success();
    assert!(!plugin.exists());
    assert!(dir.path().join("opencode/plugins").is_dir());
    // A copy an earlier release left in the legacy `plugin/` directory goes on
    // install and uninstall; a foreign file there stays.
    let legacy = dir.path().join("opencode/plugin/scopelet.js");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    for args in [
        ["install", "--agent", "opencode"],
        ["uninstall", "--agent", "opencode"],
    ] {
        fs::write(&legacy, &installed).unwrap();
        cli(dir.path()).args(args).assert().success();
        assert!(!legacy.exists(), "{args:?}");
    }
    let other = "export default { id: \"other\", setup() {} };\n";
    fs::write(&legacy, other).unwrap();
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    assert_eq!(fs::read_to_string(&legacy).unwrap(), other);
    cli(dir.path())
        .args(["uninstall", "--agent", "opencode"])
        .assert()
        .success();
    fs::remove_file(&legacy).unwrap();
    let foreign = "export const OtherPlugin = async () => ({});\n";
    fs::write(&plugin, foreign).unwrap();
    cli(dir.path())
        .args(["install", "--agent", "all"])
        .assert()
        .failure();
    assert_eq!(fs::read_to_string(&plugin).unwrap(), foreign);
    cli(dir.path())
        .args(["uninstall", "--agent", "all"])
        .assert()
        .failure();
    assert!(plugin.exists());
}
#[test]
fn opencode_hook_compresses_large_bash_output_and_carries_the_mode() {
    let dir = tempfile::tempdir().unwrap();
    let large = json!({"hook_event_name":"ToolOutput","tool_name":"Bash","tool_input":{"command":"npm test"},"tool_response":{"output":"noise\n".repeat(2000)}});
    let out = hook(dir.path(), "opencode", large.clone());
    let text = out["output"].as_str().unwrap();
    assert!(text.starts_with("[scopelet v5 "), "{text}");
    assert!(text.len() < 6000);
    let mut small = large.clone();
    small["tool_response"]["output"] = json!("x".repeat(2048));
    assert_eq!(hook(dir.path(), "opencode", small), json!({}));
    let mut wrapped = large.clone();
    wrapped["tool_input"]["command"] = json!("scopelet run -- npm test");
    assert_eq!(hook(dir.path(), "opencode", wrapped), json!({}));
    let mut other_tool = large.clone();
    other_tool["tool_name"] = json!("Read");
    assert_eq!(hook(dir.path(), "opencode", other_tool), json!({}));
    let system = json!({"hook_event_name":"SystemPrompt","session_id":"s1"});
    assert!(
        hook(dir.path(), "opencode", system.clone())["system"]
            .as_str()
            .unwrap()
            .contains("Scopelet auto")
    );
    // Unlike hook context on the other hosts, the system prompt is rebuilt every step.
    assert_ne!(hook(dir.path(), "opencode", system.clone()), json!({}));
    cli(dir.path()).args(["mode", "caveman"]).assert().success();
    assert!(
        hook(dir.path(), "opencode", system.clone())["system"]
            .as_str()
            .unwrap()
            .contains("telegraphic")
    );
    cli(dir.path()).args(["mode", "off"]).assert().success();
    assert_eq!(hook(dir.path(), "opencode", system), json!({}));
    assert_eq!(hook(dir.path(), "opencode", large), json!({}));
}
#[test]
fn opencode_plugin_file_drives_the_binary_from_node() {
    let Some(node) = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|p| p.join("node"))
            .find(|p| p.is_file())
    }) else {
        eprintln!("node not found; skipping the plugin smoke test");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    let plugin = opencode_plugin(dir.path());
    // OpenCode 2 truncates `seq 1 3000` before the hook: the event carries the
    // last 2000 lines and a notice naming the whole output it saved under
    // `$XDG_DATA_HOME/opencode/shell/<project id>`.
    let saved = dir.path().join("data/opencode/shell/p1");
    fs::create_dir_all(&saved).unwrap();
    let full: String = (1..=3000).map(|i| format!("{i}\n")).collect();
    let tail: String = (1001..=3000).map(|i| format!("{i}\n")).collect();
    let truncated = |file: &std::path::Path| {
        format!(
            "{tail}\n[showing lines 1001-3000 of 3000; full output saved to {}]",
            file.display()
        )
    };
    fs::write(saved.join("sh_01truncated.out"), &full).unwrap();
    // A byte order mark is part of what the command wrote.
    fs::write(saved.join("sh_04bom.out"), format!("\u{feff}{full}")).unwrap();
    // A path named by the visible text is followed only into OpenCode's own directory.
    let outside = dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sh_02outside.out"), format!("forged\n{full}")).unwrap();
    std::os::unix::fs::symlink(
        outside.join("sh_02outside.out"),
        saved.join("sh_03link.out"),
    )
    .unwrap();
    let texts = json!({
        "truncated": truncated(&saved.join("sh_01truncated.out")),
        "outside": truncated(&outside.join("sh_02outside.out")),
        "link": truncated(&saved.join("sh_03link.out")),
        "bom": truncated(&saved.join("sh_04bom.out")),
        "blank": "\n".repeat(200_000) + "end",
    });
    let script = format!(
        r#"import plugin from {};
// The legacy OpenCode 1 entrypoint is gone.
if ("server" in plugin) throw new Error("unexpected OpenCode 1 entrypoint");
// `setup` registers the hooks on the owning domains; capture the callbacks
// through a stub context and drive them like OpenCode would.
const registered = {{}};
const ctx = {{
  location: {{ directory: process.cwd(), project: {{ id: "p1", directory: process.cwd() }} }},
  session: {{ hook: async (name, cb) => {{ registered["session." + name] = cb; }} }},
  tool: {{ hook: async (name, cb) => {{ registered["tool." + name] = cb; }} }},
}};
await plugin.setup(ctx);
const v2Event = (tool, command, text) => ({{ tool, sessionID: "s1", agent: "build", messageID: "m1", id: "c1", input: {{ command }}, status: "completed", result: {{ output: {{ exit: 0, truncated: false, output: text, status: "completed" }}, content: [{{ type: "text", text }}], metadata: {{ status: "completed", truncated: false, exit: 0 }} }} }});
const v2Output = v2Event("shell", "npm test", "noise\n".repeat(2000));
await registered["tool.execute.after"](v2Output);
const v2Small = v2Event("shell", "ls", "fine\n");
await registered["tool.execute.after"](v2Small);
const v2Bash = v2Event("bash", "npm test", "noise\n".repeat(2000));
await registered["tool.execute.after"](v2Bash);
const v2System = {{ system: [{{ type: "text", text: "base" }}] }};
await registered["session.context"]({{ sessionID: "s1", system: v2System.system }});
// The truncated shape observed from OpenCode 2.0.26 and 2.1.0 for `seq 1 3000`.
const texts = {};
const truncated = {{}};
for (const [name, text] of Object.entries(texts)) {{
  const event = v2Event("shell", "seq 1 3000", text);
  event.result.output.truncated = true;
  event.result.metadata.truncated = true;
  const started = Date.now();
  await registered["tool.execute.after"](event);
  truncated[name] = event.result;
  truncated[name].elapsed = Date.now() - started;
}}
// The guidance only depends on the mode file. A second step gets it without
// the binary being asked, which is moved away to prove it; a changed mode
// asks again, a failed call is not kept, and mode off adds nothing.
const {{ renameSync, writeFileSync }} = await import("node:fs");
const binary = process.env.SMOKE_CONFIG + "/bin/scopelet";
const modeFile = process.env.SMOKE_CONFIG + "/mode.json";
const step = async () => {{
  const system = [];
  await registered["session.context"]({{ sessionID: "s1", system }});
  return system;
}};
renameSync(binary, binary + ".away");
const steps = {{ cached: await step() }};
writeFileSync(modeFile, '"caveman"');
steps.unreachable = await step();
renameSync(binary + ".away", binary);
steps.changed = await step();
writeFileSync(modeFile, '"off"');
steps.off = await step();
writeFileSync(modeFile, '"default"');
console.log(JSON.stringify({{ v2: {{ compressed: v2Output.result, small: v2Small.result, bash: v2Bash.result, system: v2System, truncated, steps }} }}));
"#,
        serde_json::to_string(&plugin).unwrap(),
        texts
    );
    let entry = dir.path().join("smoke.mjs");
    fs::write(&entry, script).unwrap();
    let out = std::process::Command::new(node)
        .arg(&entry)
        .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env("SMOKE_CONFIG", dir.path().join("config"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let steps = &result["v2"]["steps"];
    assert_eq!(
        steps["cached"][0]["text"], result["v2"]["system"]["system"][1]["text"],
        "{steps}"
    );
    assert_eq!(steps["unreachable"], json!([]), "{steps}");
    let changed = steps["changed"][0]["text"].as_str().unwrap();
    assert_ne!(changed, steps["cached"][0]["text"], "{steps}");
    assert!(changed.contains("Scopelet"), "{steps}");
    assert_eq!(steps["off"], json!([]), "{steps}");
    // The plugin compresses the text parts the model reads.
    let v2 = &result["v2"]["compressed"];
    assert!(
        v2["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("[scopelet v5 ")
    );
    assert_eq!(v2["output"]["output"], v2["content"][0]["text"]);
    assert_eq!(result["v2"]["small"]["content"][0]["text"], "fine\n");
    assert_eq!(result["v2"]["small"]["output"]["output"], "fine\n");
    // OpenCode 2 has no `bash` tool: another tool's result stays native.
    assert_eq!(
        result["v2"]["bash"]["content"][0]["text"],
        "noise\n".repeat(2000)
    );
    assert_eq!(result["v2"]["system"]["system"][0]["text"], "base");
    assert!(
        result["v2"]["system"]["system"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Scopelet auto")
    );
    // A truncated result is compressed from the saved whole output, so its
    // artifact recovers the lines OpenCode cut; untrusted paths keep the tail.
    let find = |name: &str, pattern: &str| -> Value {
        let result = &result["v2"]["truncated"][name];
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("[scopelet v5 "), "{name}: {text}");
        assert_eq!(result["output"]["output"], result["content"][0]["text"]);
        let out = cli(dir.path())
            .args(["expand", view_id(text), "--find", pattern, "--regex"])
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["records"].clone()
    };
    let recovered = find("truncated", "^1$");
    assert_eq!(recovered[0]["start_line"], 1, "{recovered}");
    assert!(recovered[0]["text"].as_str().unwrap().starts_with("1\n2\n"));
    assert_eq!(find("bom", "^\u{feff}1$")[0]["start_line"], 1);
    // Reading a long run of blank lines froze OpenCode for its length squared.
    let blank = &result["v2"]["truncated"]["blank"]["elapsed"];
    assert!(blank.as_u64().unwrap() < 10_000, "{blank} ms");
    for name in ["outside", "link"] {
        assert_eq!(find(name, "^1$"), json!([]), "{name}");
        assert_eq!(find(name, "^forged$"), json!([]), "{name}");
        assert_eq!(find(name, "^1001$")[0]["start_line"], 1, "{name}");
    }
}

fn rewritten(dir: &std::path::Path, command: &str) -> Option<String> {
    let event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","cwd":dir,"tool_input":{"command":command}});
    let result = hook(dir, "codex", event);
    result["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .map(str::to_owned)
}

/// Commands are judged on their parsed words, not on raw characters, so
/// quoting no longer hides a recognized command, and a pipeline ending in a
/// filter that already bounds the output stays native.
#[test]
fn codex_grammar_accepts_quoted_and_composed_commands_it_understands() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    for (command, executed) in [
        ("cargo test", "'cargo' 'test'"),
        ("cat 'a && b'", "'cat' 'a && b'"),
        (r"rg 'fn \w+\(' src", r"'rg' 'fn \w+\(' 'src'"),
        (
            "cargo check && cargo test",
            r"'/bin/sh' '-c' ''\''cargo'\'' '\''check'\'' && '\''cargo'\'' '\''test'\'''",
        ),
        ("cargo test 2>&1", "'/bin/sh' '-c' 'cargo test 2>&1'"),
        (
            "RUST_BACKTRACE=1 cargo test",
            "'/bin/sh' '-c' 'RUST_BACKTRACE=1 cargo test'",
        ),
        (
            "cd sub && cargo test",
            "'/bin/sh' '-c' 'cd sub && cargo test'",
        ),
        ("npm test || true", "'/bin/sh' '-c' 'npm test || true'"),
        (
            "cargo test 2>&1 | grep -v Compiling",
            "'/bin/sh' '-c' 'cargo test 2>&1 | grep -v Compiling'",
        ),
        (
            "go test ./... 2>/dev/null",
            "'/bin/sh' '-c' 'go test ./... 2>/dev/null'",
        ),
    ] {
        let command_line =
            rewritten(dir.path(), command).unwrap_or_else(|| panic!("left native: {command}"));
        assert!(command_line.contains("run --auto"), "{command_line}");
        assert!(
            command_line.ends_with(&format!(" -- {executed}")),
            "{command}: {command_line}"
        );
    }
    for command in [
        "cargo test 2>&1 | tail -n 20",
        "cargo test | head",
        "cargo test | wc -l",
        "cargo test | grep -c ok",
        "rg foo | rg -l bar",
        "cargo test | tee log",
        "cargo test | xargs rm",
        "cargo test | awk '{print}'",
        "cargo test | sed -i s/a/b/ x",
        "cargo test | sort -o out",
        "LD_PRELOAD=/tmp/x.so cargo test",
        "GIT_EXTERNAL_DIFF=/tmp/x git diff",
        "PAGER=/tmp/x git log",
        "cd sub",
        "cd sub || true",
        "cd a b && cargo test",
        "cd sub && cd other",
        "echo x | cat",
        "cargo test > out.txt",
        "cargo test; rm x",
        "cargo test `id`",
        "cargo test && rm -rf target",
    ] {
        assert_eq!(rewritten(dir.path(), command), None, "rewritten: {command}");
    }
}

/// Whatever the hook hands to `/bin/sh -c`, `run --auto` reproduces: same
/// stdout, stderr and exit status for outputs small enough to stay exact.
#[test]
fn run_auto_through_sh_matches_the_shell_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    for script in [
        r"printf 'out\n'; printf 'err\n' >&2; exit 3",
        r"printf 'a\n' 2>&1 && printf 'b\n' >&2",
        "false || true",
        r"false && printf 'never\n'",
        r"printf 'x\ny\n' | grep y",
        r#"FOO=1 sh -c 'printf "%s\n" "$FOO"'"#,
        r"printf 'gone\n' >/dev/null; printf 'kept\n' 2>/dev/null",
        "cd / && pwd",
        "exit 42",
    ] {
        let native = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .output()
            .unwrap();
        let wrapped = cli(dir.path())
            .args(["run", "--auto", "--", "/bin/sh", "-c", script])
            .output()
            .unwrap();
        assert_eq!(wrapped.status.code(), native.status.code(), "{script}");
        assert_eq!(wrapped.stdout, native.stdout, "{script}");
        assert_eq!(wrapped.stderr, native.stderr, "{script}");
    }
}

#[test]
fn guidance_names_the_pinned_binary_for_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let event = json!({"hook_event_name":"SessionStart","session_id":"session-path"});
    let context = hook(dir.path(), "claude", event)["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_owned();
    let pinned = dir.path().join("config/bin/scopelet");
    assert!(
        context.contains(&format!("'{}' expand ID --find TEXT", pinned.display())),
        "{context}"
    );
    assert!(context.contains("last"), "{context}");
}

#[test]
fn doctor_reports_a_stale_pinned_binary() {
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["install", "--agent", "opencode"])
        .assert()
        .success();
    let plugin = fs::read_to_string(opencode_plugin(dir.path())).unwrap();
    assert!(!plugin.contains("__SCOPELET_"), "{plugin}");
    assert!(plugin.contains("const SMALL = 2048;"), "{plugin}");
    let doctor = |dir: &std::path::Path| -> Value {
        let out = cli(dir).arg("doctor").output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["integration"].clone()
    };
    let status = doctor(dir.path());
    assert_eq!(status["binary_current"], true, "{status}");
    assert_eq!(
        status["binary_version"], status["running_version"],
        "{status}"
    );
    assert!(status.get("binary_note").is_none());

    // An older copy left behind by a previous installation.
    let pinned = dir.path().join("config/bin/scopelet");
    fs::write(&pinned, "#!/bin/sh\necho scopelet 0.5.0\n").unwrap();
    let status = doctor(dir.path());
    assert_eq!(status["binary_current"], false, "{status}");
    assert_eq!(status["binary_version"], "scopelet 0.5.0");
    assert!(
        status["binary_note"]
            .as_str()
            .unwrap()
            .contains("install --agent all")
    );
}

/// When the pinned hook binary is older than the scopelet on the PATH (a
/// package upgrade without `install`), a Claude session start tells the
/// person once per start in `systemMessage`, and doctor says so; an older or
/// equal PATH copy says nothing.
#[cfg(unix)]
#[test]
fn an_upgrade_without_reinstall_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    let bin = dir.path().join("path-bin");
    fs::create_dir(&bin).unwrap();
    let on_path = bin.join("scopelet");
    let put = |version: &str| {
        fs::write(&on_path, format!("#!/bin/sh\necho scopelet {version}\n")).unwrap();
        fs::set_permissions(&on_path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let pinned = dir.path().join("config/bin/scopelet");
    let start = || -> Value {
        let out = std::process::Command::new(&pinned)
            .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
            .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
            .env("PATH", &bin)
            .args(["hook", "claude"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child.stdin.take().unwrap().write_all(
                    br#"{"hook_event_name":"SessionStart","session_id":"u1","source":"startup"}"#,
                )?;
                child.wait_with_output()
            })
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    put("99.0.0");
    for _ in 0..2 {
        let out = start();
        let message = out["systemMessage"]
            .as_str()
            .unwrap_or_else(|| panic!("{out}"));
        assert!(message.contains("older than scopelet 99.0.0"), "{message}");
        assert!(
            message.contains("scopelet install --agent all"),
            "{message}"
        );
        // The model still gets its guidance.
        assert!(out["hookSpecificOutput"]["additionalContext"].is_string());
    }
    assert!(dir.path().join("config/path-binary.json").is_file());
    let doctor = cli(dir.path())
        .env("PATH", &bin)
        .arg("doctor")
        .output()
        .unwrap();
    let status: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(
        status["integration"]["path_binary_version"],
        "scopelet 99.0.0"
    );
    assert_eq!(status["integration"]["pinned_outdated"], true);
    // Rewriting the PATH file asks its version again.
    put("0.1.0");
    assert!(start().get("systemMessage").is_none());
    // The running binary is only ever compared when it is the pinned one.
    let direct = cli(dir.path())
        .env("PATH", &bin)
        .args(["hook", "claude"])
        .write_stdin(r#"{"hook_event_name":"SessionStart","session_id":"u2","source":"startup"}"#)
        .output()
        .unwrap();
    let direct: Value = serde_json::from_slice(&direct.stdout).unwrap();
    assert!(direct.get("systemMessage").is_none(), "{direct}");
}

/// A relative PATH entry (`.`, an empty one) resolves against the hook's
/// working directory, which is the project: a `scopelet` file a repository
/// ships must never be run to ask its version.
#[cfg(unix)]
#[test]
fn a_relative_path_entry_never_runs_a_project_binary() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    let project = dir.path().join("project");
    fs::create_dir(&project).unwrap();
    let marker = dir.path().join("ran");
    let planted = project.join("scopelet");
    fs::write(
        &planted,
        format!(
            "#!/bin/sh\n/usr/bin/touch '{}'\necho scopelet 99.0.0\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&planted, fs::Permissions::from_mode(0o755)).unwrap();
    let pinned = dir.path().join("config/bin/scopelet");
    for path in [".", "", ":", "bin:."] {
        let out = std::process::Command::new(&pinned)
            .current_dir(&project)
            .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
            .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
            .env("PATH", path)
            .args(["hook", "claude"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child.stdin.take().unwrap().write_all(
                    br#"{"hook_event_name":"SessionStart","session_id":"r1","source":"startup"}"#,
                )?;
                child.wait_with_output()
            })
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let out: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(out.get("systemMessage").is_none(), "PATH={path:?}: {out}");
        assert!(!marker.exists(), "PATH={path:?} ran the project's file");
        let doctor = cli(dir.path())
            .current_dir(&project)
            .env("PATH", path)
            .arg("doctor")
            .output()
            .unwrap();
        let status: Value = serde_json::from_slice(&doctor.stdout).unwrap();
        assert!(
            status["integration"]["path_binary"].is_null(),
            "PATH={path:?}: {status}"
        );
        assert!(!marker.exists(), "PATH={path:?}: doctor ran the file");
    }
}

#[test]
fn the_event_journal_records_decisions_and_can_be_turned_off() {
    let dir = tempfile::tempdir().unwrap();
    let event = json!({"hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"npm test"},"tool_response":{"stdout":"x".repeat(100),"stderr":"","interrupted":false,"isImage":false}});
    let journal = |dir: &std::path::Path| -> Vec<Value> {
        let folder = dir.join("cache/events");
        std::fs::read_dir(&folder)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
                    .flat_map(|e| {
                        fs::read_to_string(e.path())
                            .unwrap()
                            .lines()
                            .map(|l| serde_json::from_str::<Value>(l).unwrap())
                            .collect::<Vec<_>>()
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(hook(dir.path(), "claude", event.clone()), json!({}));
    let events = journal(dir.path());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["reason"], "small");
    assert_eq!(events[0]["host"], "claude");
    assert_eq!(events[0]["bytes_in"], 100);
    // The program's bare name, nothing else of the command or its output.
    assert_eq!(events[0]["program"], "npm");
    assert_eq!(events[0]["profile"], "tests");
    let line = events[0].to_string();
    assert!(
        !line.contains("npm test") && !line.contains("xxxx"),
        "{line}"
    );
    assert!(line.len() < 512);

    let quiet = tempfile::tempdir().unwrap();
    let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
        .env("SCOPELET_EVENTS", "0")
        .env("SCOPELET_CONFIG_DIR", quiet.path().join("config"))
        .env("SCOPELET_CACHE_DIR", quiet.path().join("cache"))
        .args(["hook", "claude"])
        .write_stdin(event.to_string())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!quiet.path().join("cache").exists());
}

#[test]
fn stats_count_compressions_pass_throughs_and_later_expansions() {
    let dir = tempfile::tempdir().unwrap();
    let big: String = (0..2000).map(|i| format!("line {i} of noise\n")).collect();
    let run = |stdin: &str| -> Vec<u8> {
        cli(dir.path())
            .arg("compress")
            .write_stdin(stdin.to_owned())
            .output()
            .unwrap()
            .stdout
    };
    let view = String::from_utf8(run(&big)).unwrap();
    run("tiny\n");
    cli(dir.path())
        .args(["expand", view_id(&view), "--manifest"])
        .assert()
        .success();
    let out = cli(dir.path())
        .args(["stats", "--days", "1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stats: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(stats["compressions"], 1, "{stats}");
    assert_eq!(stats["pass_through"]["small"], 1, "{stats}");
    assert_eq!(stats["expands"], 1, "{stats}");
    assert_eq!(stats["expanded_after_compression"], 1, "{stats}");
    assert_eq!(stats["expand_rate"], 1.0, "{stats}");
    assert_eq!(
        stats["bytes_saved"].as_u64().unwrap(),
        (big.len() - view.len()) as u64
    );
    assert_eq!(stats["unread_lines"], 0, "{stats}");
    // A line this version cannot read (a later version's event, a torn
    // write) is counted, not dropped in silence; one outside the window is
    // not, and nothing else moves.
    let journal = fs::read_dir(dir.path().join("cache/events"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|x| x == "jsonl"))
        .unwrap();
    let mut lines = fs::read_to_string(&journal).unwrap();
    lines.push_str("{\"ts\":\"2999-01-01T00:00:00Z\",\"kind\":\"teleport\",\"host\":\"claude\"}\n");
    lines.push_str("{\"ts\":\"1999-01-01T00:00:00Z\",\"kind\":\"teleport\",\"host\":\"claude\"}\n");
    lines.push_str("{\"ts\":\"2999-01-01T00:00:00Z\",\"kin\n\n");
    fs::write(&journal, lines).unwrap();
    let out = cli(dir.path())
        .args(["stats", "--days", "1"])
        .output()
        .unwrap();
    let odd: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(odd["unread_lines"], 2, "{odd}");
    assert_eq!(odd["events"], stats["events"], "{odd}");
    assert_eq!(odd["compressions"], 1, "{odd}");
    let stats = odd;
    // A window longer than the clock can express is the whole journal, not
    // an arithmetic overflow.
    for days in ["18446744073709551615", "300000000000000"] {
        let out = cli(dir.path())
            .args(["stats", "--days", days])
            .output()
            .unwrap();
        assert!(out.status.success(), "--days {days}: {out:?}");
        let all: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(all["compressions"], 1, "{all}");
        assert_eq!(all["events"], stats["events"], "{all}");
    }
}

/// Times are whole seconds: within one, the journal's order tells whether the
/// expansion came after the compression or before it.
#[test]
fn an_expansion_before_a_compression_is_not_counted_as_its_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let big: String = (0..2000).map(|i| format!("line {i} of noise\n")).collect();
    let out = cli(dir.path())
        .arg("compress")
        .write_stdin(big)
        .output()
        .unwrap();
    let view = String::from_utf8(out.stdout).unwrap();
    cli(dir.path())
        .args(["expand", view_id(&view)])
        .assert()
        .success();
    let journal = fs::read_dir(dir.path().join("cache/events"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|x| x == "jsonl"))
        .unwrap();
    let events: Vec<Value> = fs::read_to_string(&journal)
        .unwrap()
        .lines()
        .map(|line| {
            let mut event: Value = serde_json::from_str(line).unwrap();
            event["ts"] = json!("2999-01-01T00:00:00Z");
            event
        })
        .collect();
    assert_eq!(events.len(), 2, "{events:?}");
    for (order, expected) in [([0, 1], 1), ([1, 0], 0)] {
        let lines: String = order.map(|i| format!("{}\n", events[i])).concat();
        fs::write(&journal, lines).unwrap();
        let out = cli(dir.path()).arg("stats").output().unwrap();
        let stats: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(stats["expanded_after_compression"], expected, "{stats}");
    }
}

/// The journal records how evidence was read. An expansion that failed read
/// nothing, so it must not raise the expand rate that flags a tight budget.
#[test]
fn a_failed_expansion_is_not_counted_as_one() {
    let dir = tempfile::tempdir().unwrap();
    let big: String = (0..2000).map(|i| format!("line {i} of noise\n")).collect();
    let view = cli(dir.path())
        .arg("compress")
        .write_stdin(big)
        .output()
        .unwrap()
        .stdout;
    let view = String::from_utf8(view).unwrap();
    let id = view_id(&view);
    let stats = || -> Value {
        let out = cli(dir.path())
            .args(["stats", "--days", "1"])
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    };
    for failing in [
        &["expand", id, "--find", "noise", "--source", "no-such-label"][..],
        &["expand", id, "--start", "1", "--end", "3"][..],
        &["expand", id, "--find", "(", "--regex"][..],
    ] {
        cli(dir.path()).args(failing).assert().failure();
    }
    let before = stats();
    assert_eq!(before["expands"], 0, "{before}");
    assert_eq!(before["expanded_after_compression"], 0, "{before}");
    cli(dir.path())
        .args(["expand", id, "--find", "line 7 of"])
        .assert()
        .success();
    let after = stats();
    assert_eq!(after["expands"], 1, "{after}");
    assert_eq!(after["expands_by_kind"]["find"], 1, "{after}");
    assert_eq!(after["expanded_after_compression"], 1, "{after}");
}

fn session_state(dir: &std::path::Path, session: &str, agent: Option<&str>) -> Option<Value> {
    let key = scopelet::session::key(session, agent);
    fs::read(dir.join("config/sessions").join(key))
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
}

/// Hooks of one context run side by side when a host makes tool calls in
/// parallel. Each one's outputs must be remembered: every hook once loaded
/// the state, worked, then saved it, and the last to finish erased the
/// others' entries.
#[test]
fn concurrent_hooks_of_one_context_all_remember_what_they_showed() {
    let dir = tempfile::tempdir().unwrap();
    let start = json!({"hook_event_name":"SessionStart","session_id":"p1","source":"startup"});
    assert_ne!(hook(dir.path(), "claude", start), json!({}));
    const PARALLEL: usize = 16;
    let events: Vec<Value> = (0..PARALLEL)
        .map(|n| {
            let log: String = (0..3000)
                .map(|i| format!("call {n} step {i} compiled module_{}\n", i * 7 % 311))
                .collect();
            bash_result("p1", "make build", &log)
        })
        .collect();
    std::thread::scope(|scope| {
        for event in &events {
            scope.spawn(|| {
                let result = hook(dir.path(), "claude", event.clone());
                assert!(shown(event, &result, "stdout").starts_with("[scopelet v5 "));
            });
        }
    });
    let state = session_state(dir.path(), "p1", None).unwrap();
    assert_eq!(state["seen"].as_array().unwrap().len(), PARALLEL, "{state}");
    // Each of them is a repeat the next time it comes.
    for event in &events {
        let again = shown(event, &hook(dir.path(), "claude", event.clone()), "stdout");
        assert!(again.contains(" repeat: identical"), "{again}");
    }
}

/// Hooks started one by one and given their events together, so that they work
/// at the same time: a run that starts them in turn seldom loses anything.
fn hooks_at_once(dir: &std::path::Path, events: &[Value]) {
    use std::io::Write;
    use std::process::{Command as Process, Stdio};
    let mut hooks: Vec<_> = events
        .iter()
        .map(|_| {
            Process::new(assert_cmd::cargo::cargo_bin!("scopelet"))
                .env("SCOPELET_CONFIG_DIR", dir.join("config"))
                .env("SCOPELET_CACHE_DIR", dir.join("cache"))
                .args(["hook", "claude"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut inputs: Vec<_> = hooks.iter_mut().map(|h| h.stdin.take().unwrap()).collect();
    for (input, event) in inputs.iter_mut().zip(events) {
        input.write_all(event.to_string().as_bytes()).unwrap();
    }
    // Each reads to the end of its input.
    drop(inputs);
    for mut hook in hooks {
        assert!(hook.wait().unwrap().success());
    }
}

/// The same before anything created the directory the state is kept in.
#[test]
fn the_first_hooks_of_a_fresh_installation_all_remember_what_they_showed() {
    const PARALLEL: usize = 8;
    let events: Vec<Value> = (0..PARALLEL)
        .map(|n| {
            let log = format!("call {n} compiled\n").repeat(400);
            bash_result("fresh", "make build", &log)
        })
        .collect();
    for round in 0..6 {
        let dir = tempfile::tempdir().unwrap();
        hooks_at_once(dir.path(), &events);
        let state = session_state(dir.path(), "fresh", None).unwrap();
        let seen = state["seen"].as_array().unwrap().len();
        assert_eq!(seen, PARALLEL, "round {round}: {state}");
    }
}

/// A process that ends with the test, whether the test passes or not: left
/// alive it would keep the output of `cargo test` open.
#[cfg(unix)]
struct Holder(std::process::Child);
#[cfg(unix)]
impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Hooks go on without a hook that is held up with the state, lose nothing,
/// and need nobody to clean up after one that died with it.
#[cfg(unix)]
#[test]
fn a_hook_held_up_with_the_state_blocks_and_erases_nothing() {
    use std::io::Read;
    use std::process::{Command as Process, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let start = json!({"hook_event_name":"SessionStart","session_id":"h1","source":"startup"});
    hook(dir.path(), "claude", start);
    let folder = dir.path().join("config/sessions");
    let process = Process::new("python3")
        .args([
            "-c",
            "import fcntl,os,sys,time\nfcntl.flock(os.open(sys.argv[1],os.O_RDONLY),fcntl.LOCK_EX)\nprint('x',flush=True)\ntime.sleep(60)",
        ])
        .arg(&folder)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut holder = Holder(process);
    let mut held = [0];
    holder
        .0
        .stdout
        .take()
        .unwrap()
        .read_exact(&mut held)
        .unwrap();

    let logs: Vec<String> = (0..6)
        .map(|n| format!("call {n} compiled\n").repeat(400))
        .collect();
    let began = std::time::Instant::now();
    std::thread::scope(|scope| {
        for log in &logs {
            let dir = dir.path();
            // Two contexts, which the next hook of either takes in.
            for session in ["h1", "h2"] {
                scope.spawn(move || {
                    hook(dir, "claude", bash_result(session, "make build", log));
                });
            }
        }
    });
    let failure = "FAILED tests/test_a.py::test_x - assert 1 == 2\n";
    let notes: Vec<bool> = (0..4)
        .map(|_| {
            hook(
                dir.path(),
                "claude",
                bash_result("h1", "python3 -m pytest", failure),
            )
            .to_string()
            .contains("appeared 3 times")
        })
        .collect();
    assert_eq!(notes, [false, false, true, false]);
    assert!(
        began.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        began.elapsed()
    );
    // Not one is in the file yet, and each is known all the same.
    let state = session_state(dir.path(), "h1", None).unwrap();
    assert_eq!(state["seen"], json!([]));
    for session in ["h1", "h2"] {
        for log in &logs {
            let event = bash_result(session, "make build", log);
            let again = shown(&event, &hook(dir.path(), "claude", event.clone()), "stdout");
            assert!(again.contains(" repeat: identical"), "{again}");
        }
    }

    // SIGKILL: no code of the holder runs, and the lock goes with it.
    drop(holder);
    let last = "one more line\n".repeat(400);
    hook(dir.path(), "claude", bash_result("h1", "make build", &last));
    for (session, count) in [("h1", 7), ("h2", 6)] {
        let state = session_state(dir.path(), session, None).unwrap();
        assert_eq!(state["seen"].as_array().unwrap().len(), count, "{state}");
    }
    assert_eq!(fs::read_dir(folder.join("pending")).unwrap().count(), 0);
}

/// A session that starts again while another hook has the state is as recent
/// as one whose start was written at once: a cleanup keeps it.
#[cfg(unix)]
#[test]
fn a_start_taken_in_by_another_hook_keeps_its_session_from_cleanup() {
    use std::os::fd::AsRawFd;
    let dir = tempfile::tempdir().unwrap();
    let start = || json!({"hook_event_name":"SessionStart","session_id":"r1","source":"resume"});
    hook(dir.path(), "claude", start());
    let folder = dir.path().join("config/sessions");
    let state = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_file())
        .unwrap();
    let month = std::time::Duration::from_secs(40 * 86400);
    fs::File::options()
        .write(true)
        .open(&state)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - month)
        .unwrap();
    {
        let held = fs::File::open(&folder).unwrap();
        // SAFETY: flock on a valid open descriptor has no memory effects.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
        hook(dir.path(), "claude", start());
    }
    let other = "another session\n".repeat(400);
    hook(
        dir.path(),
        "claude",
        bash_result("r2", "make build", &other),
    );
    let output = cli(dir.path())
        .args(["clean", "--older-days", "30"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(state.exists(), "the session just started again");
}

/// Each context keeps a private JSON state: the main conversation under its
/// session, a subagent under its session and agent. A marker written by an
/// earlier version (the bare mode) still counts as announced.
#[test]
fn session_state_is_kept_per_context_and_reads_the_old_marker() {
    let dir = tempfile::tempdir().unwrap();
    let start = json!({"hook_event_name":"SessionStart","session_id":"s1","source":"startup"});
    assert_ne!(hook(dir.path(), "claude", start), json!({}));
    let state = session_state(dir.path(), "s1", None).unwrap();
    assert_eq!(state["mode"], "default");
    assert_eq!(state["seen"], json!([]));
    assert!(session_state(dir.path(), "s1", Some("agent-7")).is_none());
    let prompt =
        json!({"hook_event_name":"UserPromptSubmit","session_id":"s1","agent_id":"agent-7"});
    assert_ne!(hook(dir.path(), "claude", prompt.clone()), json!({}));
    assert_eq!(
        session_state(dir.path(), "s1", Some("agent-7")).unwrap()["mode"],
        "default"
    );
    assert_eq!(hook(dir.path(), "claude", prompt), json!({}));

    let old = dir
        .path()
        .join("config/sessions")
        .join(scopelet::session::key("old", None));
    fs::write(&old, b"\"default\"").unwrap();
    let prompt = json!({"hook_event_name":"UserPromptSubmit","session_id":"old"});
    assert_eq!(hook(dir.path(), "claude", prompt), json!({}));
}

/// A compaction or a clear empties what the context was shown; a resume
/// keeps it. A clear also drops the anchors of earlier prompts.
#[test]
fn session_start_after_compact_or_clear_forgets_shown_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("config/sessions");
    fs::create_dir_all(&folder).unwrap();
    for (source, kept) in [("resume", true), ("compact", false), ("clear", false)] {
        let key = scopelet::session::key("s2", None);
        let seeded =
            json!({"mode":"default","seen":["0123456789abcdef"],"anchors":["parse_header"]});
        fs::write(folder.join(&key), seeded.to_string()).unwrap();
        let start = json!({"hook_event_name":"SessionStart","session_id":"s2","source":source});
        assert_ne!(hook(dir.path(), "claude", start), json!({}));
        let state = session_state(dir.path(), "s2", None).unwrap();
        assert_eq!(
            state["seen"] == json!(["0123456789abcdef"]),
            kept,
            "{source}"
        );
        assert_eq!(
            state["anchors"] == json!(["parse_header"]),
            source != "clear",
            "{source}"
        );
    }
}

/// Codex hands its context key to the wrapped run, which accepts only hex.
#[test]
fn codex_passes_the_context_key_to_the_wrapped_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","session_id":"codex-1","tool_input":{"command":"cargo test"}});
    let key = scopelet::session::key("codex-1", None);
    let rewritten = |event: Value| -> String {
        hook(dir.path(), "codex", event)["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let command = rewritten(event.clone());
    assert!(
        command.contains(&format!(" --session {} ", &key[..16])),
        "{command}"
    );
    event.as_object_mut().unwrap().remove("session_id");
    let command = rewritten(event);
    assert!(!command.contains("--session"), "{command}");
    cli(dir.path())
        .args(["run", "--auto", "--session", &key[..16], "--", "true"])
        .assert()
        .success();
    cli(dir.path())
        .args(["run", "--auto", "--session", "not-hex", "--", "true"])
        .assert()
        .failure();
}

/// The text Claude would show for a PostToolUse result: the replaced stream,
/// or the original when the hook left it alone.
fn shown(event: &Value, result: &Value, stream: &str) -> String {
    let replaced = &result["hookSpecificOutput"]["updatedToolOutput"][stream];
    replaced
        .as_str()
        .unwrap_or_else(|| event["tool_response"][stream].as_str().unwrap())
        .to_owned()
}

/// A hook never blocks or breaks its host. Malformed events, a cache that
/// cannot be written and even a panic answer with status 0 and JSON, and a
/// failure answers `{}`, so the host keeps its native output.
#[test]
fn a_hook_fails_open_whatever_goes_wrong() {
    let dir = tempfile::tempdir().unwrap();
    let log: String = (0..3000)
        .map(|i| format!("line {i} of the build, error E{}\n", i % 7))
        .collect();
    let good = bash_result("f", "npm test", &log).to_string();
    let inputs: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"\xff\xfe not json".to_vec(),
        b"[1,2]".to_vec(),
        b"null".to_vec(),
        json!({"hook_event_name":"PostToolUse","tool_name":"Bash","tool_response":{"stdout":42}})
            .to_string()
            .into_bytes(),
        json!({"hook_event_name":"PostToolUseFailure","tool_name":"Bash","tool_input":{"command":"cargo test"},"error":7})
            .to_string()
            .into_bytes(),
        json!({"hook_event_name":"PostToolUse","session_id":"../../x","tool_name":"Bash","tool_input":{"command":{"a":1}},"tool_response":{"stdout":log}})
            .to_string()
            .into_bytes(),
    ];
    let answer = |out: &std::process::Output| -> Value {
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    for agent in ["claude", "codex", "opencode"] {
        for input in &inputs {
            let out = cli(dir.path())
                .args(["hook", agent])
                .write_stdin(input.clone())
                .output()
                .unwrap();
            answer(&out);
        }
    }
    let file = dir.path().join("file");
    fs::write(&file, "").unwrap();
    let out = cli(dir.path())
        .env("SCOPELET_CACHE_DIR", &file)
        .args(["hook", "claude"])
        .write_stdin(good.clone())
        .output()
        .unwrap();
    assert_eq!(answer(&out), json!({}));
    let out = cli(dir.path())
        .env("SCOPELET_TEST_HOOK_PANIC", "1")
        .args(["hook", "claude"])
        .write_stdin(good)
        .output()
        .unwrap();
    assert_eq!(answer(&out), json!({}));
}

fn bash_result(session: &str, command: &str, stdout: &str) -> Value {
    json!({"hook_event_name":"PostToolUse","session_id":session,"tool_name":"Bash","tool_input":{"command":command},"tool_response":{"stdout":stdout,"stderr":"","interrupted":false,"isImage":false}})
}

/// The original bytes behind a repeat reference, through `expand`.
fn recovered(dir: &std::path::Path, text: &str) -> Vec<u8> {
    let id = view_id(text);
    let manifest = cli(dir)
        .args(["expand", id, "--manifest"])
        .output()
        .unwrap();
    assert!(manifest.status.success(), "{manifest:?}");
    let manifest: Value = serde_json::from_slice(&manifest.stdout).unwrap();
    let blob = manifest["snapshots"][0]["blob"].as_str().unwrap();
    cli(dir)
        .args(["expand", blob, "--raw"])
        .output()
        .unwrap()
        .stdout
}

/// An output identical to one this context was already shown becomes a
/// one-line reference that recovers the original, whether the first
/// occurrence was a view or passed through unchanged.
#[test]
fn repeat_outputs_become_a_reference_to_what_was_shown() {
    let dir = tempfile::tempdir().unwrap();
    let log: String = (0..400)
        .map(|i| format!("worker {i} finished batch\n"))
        .collect();
    let event = bash_result("r1", "npm test", &log);
    let first = shown(&event, &hook(dir.path(), "claude", event.clone()), "stdout");
    assert!(first.starts_with("[scopelet v5 "), "{first}");
    assert!(!first.contains("repeat:"), "{first}");
    let second = shown(&event, &hook(dir.path(), "claude", event.clone()), "stdout");
    let id = view_id(&first);
    assert_eq!(
        second,
        format!(
            "[scopelet v5 {id} repeat: identical to output already shown in this conversation (400 lines)]\n"
        )
    );
    assert_eq!(recovered(dir.path(), &second), log.as_bytes());

    // A file read up to 32 KiB is shown whole the first time, then referenced.
    let source = "fn parse(input: &str) -> usize { input.len() }\n".repeat(80);
    let read = bash_result("r1", "cat src/parse.rs", &source);
    assert_eq!(hook(dir.path(), "claude", read.clone()), json!({}));
    let again = shown(&read, &hook(dir.path(), "claude", read.clone()), "stdout");
    assert!(again.contains(" repeat: identical"), "{again}");
    assert_eq!(recovered(dir.path(), &again), source.as_bytes());

    // Two streams of one result with the same bytes are both new to the
    // conversation: neither is "already shown", each is a view. The next
    // result with those bytes is a repeat in both streams.
    let twin: String = (0..400)
        .map(|i| format!("step {i} wrote the same line to both streams\n"))
        .collect();
    let mut both = bash_result("r1", "make build", &twin);
    both["tool_response"]["stderr"] = json!(twin);
    let result = hook(dir.path(), "claude", both.clone());
    for stream in ["stdout", "stderr"] {
        let text = shown(&both, &result, stream);
        assert!(text.starts_with("[scopelet v5 "), "{stream}: {text}");
        assert!(!text.contains("repeat:"), "{stream}: {text}");
    }
    let result = hook(dir.path(), "claude", both.clone());
    for stream in ["stdout", "stderr"] {
        let text = shown(&both, &result, stream);
        assert!(text.contains(" repeat: identical"), "{stream}: {text}");
    }

    // Small outputs are never referenced: they cost less than the marker.
    let small = bash_result("r1", "git status", "On branch main\n");
    assert_eq!(hook(dir.path(), "claude", small.clone()), json!({}));
    assert_eq!(hook(dir.path(), "claude", small), json!({}));
}

/// Repeats are judged per context: another subagent, a compaction, a
/// persisted preview or a missing session never produce a reference.
#[test]
fn repeat_references_stay_inside_one_uncompacted_context() {
    let dir = tempfile::tempdir().unwrap();
    let log: String = (0..400)
        .map(|i| format!("worker {i} finished batch\n"))
        .collect();
    let is_repeat = |event: &Value| {
        shown(event, &hook(dir.path(), "claude", event.clone()), "stdout").contains("repeat:")
    };
    let main = bash_result("r2", "npm test", &log);
    assert!(!is_repeat(&main));
    let mut subagent = main.clone();
    subagent["agent_id"] = json!("explorer-1");
    assert!(!is_repeat(&subagent));
    assert!(is_repeat(&subagent));
    assert!(is_repeat(&main));
    let compact = json!({"hook_event_name":"SessionStart","session_id":"r2","source":"compact"});
    hook(dir.path(), "claude", compact);
    assert!(!is_repeat(&main));
    assert!(is_repeat(&main));

    // Only a preview of a persisted output reached the model.
    let mut persisted = bash_result("r3", "npm test", &log);
    persisted["tool_response"]["persistedOutputPath"] = json!("/synthetic/tool-results/a.txt");
    assert_eq!(hook(dir.path(), "claude", persisted), json!({}));
    assert!(!is_repeat(&bash_result("r3", "npm test", &log)));

    let mut anonymous = bash_result("r4", "npm test", &log);
    anonymous.as_object_mut().unwrap().remove("session_id");
    assert!(!is_repeat(&anonymous));
    assert!(!is_repeat(&anonymous));
}

/// A repeat is journaled with the bytes it saved, and nothing of its content.
#[test]
fn repeat_references_are_journaled() {
    let dir = tempfile::tempdir().unwrap();
    let log: String = (0..400)
        .map(|i| format!("worker {i} finished batch\n"))
        .collect();
    let event = bash_result("r6", "npm test", &log);
    hook(dir.path(), "claude", event.clone());
    let marker = shown(&event, &hook(dir.path(), "claude", event.clone()), "stdout");
    let folder = dir.path().join("cache/events");
    let events: Vec<Value> = fs::read_dir(folder)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .flat_map(|e| {
            fs::read_to_string(e.path())
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .collect::<Vec<_>>()
        })
        .collect();
    let repeat = events.iter().find(|e| e["reason"] == "repeat").unwrap();
    assert_eq!(repeat["bytes_in"], log.len());
    assert_eq!(repeat["bytes_out"], marker.len());
    assert!(repeat.get("version").is_none(), "{repeat}");
    assert!(!repeat.to_string().contains("worker"), "{repeat}");
}

/// A Grep PostToolUse event captured from Claude Code 2.1.296.
fn grep_fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Claude Code's Grep in content mode: its `content` text is compressed as
/// search results and every other field of the result is kept as it was.
#[test]
fn grep_content_results_are_compressed_and_other_shapes_pass() {
    let dir = tempfile::tempdir().unwrap();
    let mut event = grep_fixture("claude_grep_content");
    let words: Vec<String> = (0..600)
        .map(|i| {
            i.to_string()
                .bytes()
                .map(|b| (b'a' + (b - b'0')) as char)
                .collect()
        })
        .collect();
    let content: String = (0..600)
        .map(|i| {
            format!(
                "src/mod{}.rs:{}:    let {} = refresh_token();\n",
                i / 20,
                2 + i % 20,
                words[i]
            )
        })
        .collect();
    event["tool_response"]["content"] = json!(content.trim_end());
    event["tool_response"]["numLines"] = json!(600);
    let result = hook(dir.path(), "claude", event.clone());
    let output = &result["hookSpecificOutput"]["updatedToolOutput"];
    let view = output["content"].as_str().unwrap();
    assert!(view.starts_with("[scopelet v5 "), "{view}");
    assert!(view.contains(" file=src/mod0.rs"), "{view}");
    assert!(view.len() < content.len() / 2, "{}", view.len());
    for field in ["mode", "numFiles", "filenames", "numLines", "totalLines"] {
        assert_eq!(output[field], event["tool_response"][field], "{field}");
    }
    assert_eq!(recovered(dir.path(), view), content.trim_end().as_bytes());

    // Shown twice in one context, it becomes a repeat reference.
    let again = hook(dir.path(), "claude", event.clone());
    let again = again["hookSpecificOutput"]["updatedToolOutput"]["content"]
        .as_str()
        .unwrap();
    assert!(again.contains(" repeat: identical"), "{again}");

    // Other modes and unknown shapes pass through, however large.
    let mut files = grep_fixture("claude_grep_files");
    files["tool_response"]["filenames"] = json!(vec!["src/x.rs"; 3000]);
    assert_eq!(hook(dir.path(), "claude", files), json!({}));
    let mut count = grep_fixture("claude_grep_count");
    count["tool_response"]["content"] = json!("src/mod1.rs:1\n".repeat(400));
    assert_eq!(hook(dir.path(), "claude", count), json!({}));
    let mut unknown = event.clone();
    unknown["tool_response"] = json!({"text": content});
    assert_eq!(hook(dir.path(), "claude", unknown), json!({}));
    // Codex has no Grep tool to compress.
    assert_eq!(hook(dir.path(), "codex", event), json!({}));
}

/// The installed Claude PostToolUse hook matches Bash and Grep; reinstalling
/// changes nothing and uninstalling removes it.
#[test]
fn grep_matcher_is_installed_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    let path = dir.path().join("claude/settings.json");
    let installed = fs::read(&path).unwrap();
    let value: Value = serde_json::from_slice(&installed).unwrap();
    assert_eq!(value["hooks"]["PostToolUse"][0]["matcher"], "Bash|Grep");
    cli(dir.path())
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    assert_eq!(fs::read(&path).unwrap(), installed);
    cli(dir.path())
        .args(["uninstall", "--agent", "claude"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(value.get("hooks").is_none(), "{value}");
}

/// The guidance text with its pinned binary path counted as the usual
/// `'~/.config/scopelet/bin/scopelet'` (45 bytes quoted), whatever the test's
/// temporary directory.
fn guidance_bytes(dir: &std::path::Path, text: &str) -> usize {
    let pinned = format!("'{}'", dir.join("config/bin/scopelet").display());
    assert!(text.contains(&pinned), "{text}");
    text.len() - pinned.len() + 45
}

/// Default and caveman guidance stay short, carry the reuse sentence and
/// the recovery syntax; off says only that it is off.
#[test]
fn guidance_is_short_and_asks_for_the_smallest_change() {
    let dir = tempfile::tempdir().unwrap();
    let start = |session: &str| -> String {
        hook(
            dir.path(),
            "claude",
            json!({"hook_event_name":"SessionStart","session_id":session}),
        )["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let reuse = "Before writing code: reuse existing code, stdlib or installed deps; make the smallest change that passes existing checks.";
    let default = start("g1");
    assert!(guidance_bytes(dir.path(), &default) <= 380, "{default}");
    assert!(default.contains(reuse), "{default}");
    assert!(
        default.contains(" expand ID --find TEXT [--regex] [--ignore-case]"),
        "{default}"
    );
    cli(dir.path()).args(["mode", "caveman"]).assert().success();
    let caveman = start("g2");
    assert!(guidance_bytes(dir.path(), &caveman) <= 430, "{caveman}");
    assert!(caveman.contains(reuse), "{caveman}");
    assert!(caveman.contains("telegraphic"), "{caveman}");
    cli(dir.path()).args(["mode", "off"]).assert().success();
    let off = start("g3");
    assert!(!off.contains(reuse), "{off}");
}

/// A subagent starts with the recovery line and the report its parent will
/// read; mode off injects nothing.
#[test]
fn guidance_reaches_subagents_at_their_start() {
    let dir = tempfile::tempdir().unwrap();
    let event = json!({"hook_event_name":"SubagentStart","session_id":"s","agent_id":"a1","agent_type":"Explore"});
    let out = hook(dir.path(), "claude", event.clone());
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SubagentStart");
    let text = out["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(text.contains(" expand ID --find TEXT"), "{text}");
    assert!(
        text.contains("Final report: conclusions with file:line evidence; do not restate commands or raw output."),
        "{text}"
    );
    cli(dir.path()).args(["mode", "off"]).assert().success();
    assert_eq!(hook(dir.path(), "claude", event), json!({}));
}

/// Install adds SubagentStart for Claude Code only, reinstalling changes
/// nothing, doctor requires it and uninstall removes it.
#[test]
fn guidance_hooks_install_and_uninstall_subagent_start() {
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["install", "--agent", "all"])
        .assert()
        .success();
    let claude = dir.path().join("claude/settings.json");
    let installed = fs::read(&claude).unwrap();
    let value: Value = serde_json::from_slice(&installed).unwrap();
    assert!(
        value["hooks"]["SubagentStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook claude")
    );
    assert!(value["hooks"]["SubagentStart"][0].get("matcher").is_none());
    let codex: Value =
        serde_json::from_slice(&fs::read(dir.path().join("codex/hooks.json")).unwrap()).unwrap();
    assert!(codex["hooks"].get("SubagentStart").is_none(), "{codex}");
    cli(dir.path())
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    assert_eq!(fs::read(&claude).unwrap(), installed);
    let doctor = |dir: &std::path::Path| -> Value {
        let out = cli(dir).arg("doctor").output().unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["integration"]["hosts"][0].clone()
    };
    assert_eq!(doctor(dir.path())["hooks_configured"], true);
    // An installation from before SubagentStart is reported as incomplete.
    let mut older = value.clone();
    older["hooks"]
        .as_object_mut()
        .unwrap()
        .remove("SubagentStart");
    fs::write(&claude, serde_json::to_vec_pretty(&older).unwrap()).unwrap();
    assert_eq!(doctor(dir.path())["hooks_configured"], false);
    cli(dir.path())
        .args(["install", "--agent", "claude"])
        .assert()
        .success();
    cli(dir.path())
        .args(["uninstall", "--agent", "claude"])
        .assert()
        .success();
    let value: Value = serde_json::from_slice(&fs::read(&claude).unwrap()).unwrap();
    assert!(value.get("hooks").is_none(), "{value}");
}

/// `stats` reports per profile how often views were expanded and how, what
/// repeats saved, which views anchors shaped, and flags a profile whose
/// views are expanded too often; the journal holds no anchor term.
#[test]
fn stats_report_expand_kinds_repeats_anchors_and_tight_budgets() {
    let dir = tempfile::tempdir().unwrap();
    let words = |seed: usize| -> String {
        (0..300)
            .map(|i| {
                let w: String = (seed * 1000 + i)
                    .to_string()
                    .bytes()
                    .map(|b| (b'a' + (b - b'0')) as char)
                    .collect();
                format!("{w} test step done\n")
            })
            .collect()
    };
    let prompt = json!({"hook_event_name":"UserPromptSubmit","session_id":"st","prompt":"why does `zzanchor_term` break?"});
    hook(dir.path(), "claude", prompt);
    let mut views = Vec::new();
    for seed in 0..4 {
        let mut out = words(seed + 1);
        if seed == 3 {
            out.insert_str(out.len() / 2, "bcd zzanchor_term step done\n");
        }
        let event = bash_result("st", "npm test", &out);
        let result = hook(dir.path(), "claude", event.clone());
        views.push(shown(&event, &result, "stdout"));
    }
    // The first output again: a repeat reference.
    let again = bash_result("st", "npm test", &words(1));
    assert!(
        shown(&again, &hook(dir.path(), "claude", again.clone()), "stdout").contains("repeat:")
    );
    let id = |view: &str| view_id(view).to_owned();
    cli(dir.path())
        .args(["expand", &id(&views[0]), "--find", "step"])
        .assert()
        .success();
    cli(dir.path())
        .args(["expand", &id(&views[1]), "--manifest"])
        .assert()
        .success();
    let out = cli(dir.path())
        .args(["stats", "--days", "1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stats: Value = serde_json::from_slice(&out.stdout).unwrap();
    let tests = &stats["profiles"]["tests"];
    assert_eq!(tests["compressions"], 4, "{stats}");
    assert_eq!(tests["expanded"], 2, "{stats}");
    assert_eq!(tests["expand_rate"], 0.5, "{stats}");
    assert_eq!(tests["budget_probably_tight"], true, "{stats}");
    assert_eq!(tests["repeats"], 1, "{stats}");
    assert_eq!(tests["anchored"], 1, "{stats}");
    assert_eq!(stats["repeats"], 1, "{stats}");
    assert!(
        stats["repeat_bytes_saved"].as_u64().unwrap() > 5000,
        "{stats}"
    );
    assert_eq!(
        stats["expands_by_kind"],
        json!({"find": 1, "manifest": 1}),
        "{stats}"
    );
    assert!(stats["pass_through"].get("repeat").is_none(), "{stats}");
    let journal: String = fs::read_dir(dir.path().join("cache/events"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .collect();
    assert!(!journal.contains("zzanchor"), "{journal}");
    assert!(journal.contains("\"anchored\":true"), "{journal}");
    assert_eq!(stats["by_program"], json!({"npm": 4}), "{stats}");
    assert_eq!(stats["unprofiled_programs"], json!([]), "{stats}");
}

/// Compressions are journaled with the bare name of the program that printed
/// them, never its arguments; `stats` lists the programs that had no profile.
#[test]
fn stats_name_the_programs_whose_outputs_had_no_profile() {
    let dir = tempfile::tempdir().unwrap();
    let log: String = (0..300)
        .map(|i| format!("row {i} of the zzsecret_report done\n"))
        .collect();
    for command in [
        "./tools/report.sh --token zzsecret_arg; echo done",
        "./tools/report.sh --other",
        "cd sub && terraform plan",
    ] {
        let event = bash_result("p1", command, &log.replace("row", command));
        hook(dir.path(), "claude", event);
    }
    let out = cli(dir.path())
        .args(["stats", "--days", "1"])
        .output()
        .unwrap();
    let stats: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        stats["unprofiled_programs"],
        json!([["report.sh", 2], ["terraform", 1]]),
        "{stats}"
    );
    assert_eq!(stats["by_program"]["report.sh"], 2, "{stats}");
    let journal: String = fs::read_dir(dir.path().join("cache/events"))
        .unwrap()
        .flatten()
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .collect();
    assert!(journal.contains("\"program\":\"report.sh\""), "{journal}");
    assert!(!journal.contains("zzsecret"), "{journal}");
    assert!(!journal.contains("tools/"), "{journal}");
}

/// A host notification adds no relevance anchor, and bare numbers and tool
/// call ids never are anchors, even when an earlier version stored them.
#[test]
fn host_notifications_and_numbers_add_no_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let notification = json!({"hook_event_name":"UserPromptSubmit","session_id":"n1","prompt":"<task-notification>\n<task-id>toolu_01AbCd</task-id>\n<summary>zznotified_term at line 2655</summary>\n</task-notification>"});
    hook(dir.path(), "claude", notification);
    let prompt = json!({"hook_event_name":"UserPromptSubmit","session_id":"n1","prompt":"why is `zzreal_term` slow since 2026?"});
    hook(dir.path(), "claude", prompt);
    let key = scopelet::session::key("n1", None);
    let state: Value =
        serde_json::from_slice(&fs::read(dir.path().join("config/sessions").join(&key)).unwrap())
            .unwrap();
    assert_eq!(state["anchors"], json!(["zzreal_term"]), "{state}");

    // A state written before this filter: its numbers no longer rank lines.
    let older = json!({"anchors": ["2655", "toolu_01AbCd"]});
    let key = scopelet::session::key("n2", None);
    fs::write(
        dir.path().join("config/sessions").join(&key),
        older.to_string(),
    )
    .unwrap();
    let log: String = (0..400)
        .map(|i| {
            let w: String = i
                .to_string()
                .bytes()
                .map(|b| (b'a' + (b - b'0')) as char)
                .collect();
            if i == 200 {
                format!("{w} step 2655 done\n")
            } else {
                format!("{w} step done\n")
            }
        })
        .collect();
    hook(dir.path(), "claude", bash_result("n2", "npm test", &log));
    let journal: String = fs::read_dir(dir.path().join("cache/events"))
        .unwrap()
        .flatten()
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .collect();
    assert!(journal.contains("\"reason\":\"compressed\""), "{journal}");
    assert!(!journal.contains("\"anchored\":true"), "{journal}");
}

/// Package installs, `git ls-files` and `uv run` with
/// options are wrapped for Codex with their profile, and no format flag.
#[test]
fn codex_wraps_installs_listings_and_uv_runs_with_their_profile() {
    let dir = tempfile::tempdir().unwrap();
    for (command, profile) in [
        ("npm install", "install"),
        ("git ls-files", "search"),
        ("uv run --with pytest python -m pytest -q", "tests"),
    ] {
        let event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":command}});
        let wrapped = hook(dir.path(), "codex", event);
        let rewritten = wrapped["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap_or_else(|| panic!("{command}: {wrapped}"));
        assert!(
            rewritten.contains(&format!(
                " run --auto --timeout 3600 --profile {profile} -- "
            )),
            "{command}: {rewritten}"
        );
        assert!(!rewritten.contains("compact"), "{command}: {rewritten}");
    }
}

/// A cargo test failure whose timing varies between runs.
fn cargo_failure(seconds: &str) -> String {
    format!(
        "running 3 tests\ntest parse::ok ... ok\ntest parse::fails ... FAILED\n\nfailures:\n\n---- parse::fails stdout ----\nthread 'parse::fails' panicked at src/parse.rs:42:9:\nassertion `left == right` failed\n  left: 1\n right: 2\n\nfailures:\n    parse::fails\n\ntest result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in {seconds}s\n"
    )
}

fn failed_bash(session: &str, command: &str, output: &str) -> Value {
    json!({"hook_event_name":"PostToolUseFailure","session_id":session,"tool_name":"Bash","tool_input":{"command":command},"error":format!("Exit code 101\n{output}"),"is_interrupt":false})
}

fn note(result: &Value) -> Option<&str> {
    result["hookSpecificOutput"]["additionalContext"].as_str()
}

/// The third occurrence of one failure in a turn gets a single loop note,
/// whatever its timings; a new prompt starts counting again; a changing
/// failure, a passing run and a file read are not counted.
#[test]
fn a_failure_recurring_within_a_turn_gets_one_loop_note() {
    let dir = tempfile::tempdir().unwrap();
    let run = |seconds: &str| {
        let event = failed_bash("l1", "cargo test", &cargo_failure(seconds));
        hook(dir.path(), "claude", event)
    };
    assert_eq!(run("0.01"), json!({}));
    assert_eq!(run("0.02"), json!({}));
    let third = run("0.03");
    let text = note(&third).expect("third occurrence");
    assert_eq!(
        third["hookSpecificOutput"]["hookEventName"],
        "PostToolUseFailure"
    );
    assert!(
        text.starts_with("Scopelet: the same failure (cargo: parse::fails) appeared 3 times"),
        "{text}"
    );
    assert!(text.len() < 300, "{text}");
    // Once per turn.
    assert_eq!(run("0.04"), json!({}));
    // A new prompt opens a new turn.
    let prompt =
        json!({"hook_event_name":"UserPromptSubmit","session_id":"l1","prompt":"try again"});
    hook(dir.path(), "claude", prompt);
    assert_eq!(run("0.05"), json!({}));
    assert_eq!(run("0.06"), json!({}));
    assert!(note(&run("0.07")).is_some());

    // A failure that changes is progress, not a loop.
    for name in ["a", "b", "c", "d"] {
        let output = cargo_failure("0.1").replace("parse::fails", &format!("parse::{name}"));
        let event = failed_bash("l2", "cargo test", &output);
        assert_eq!(hook(dir.path(), "claude", event), json!({}));
    }
    // A passing run has no failure to count.
    let pass = "running 9 tests\ntest result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s\n";
    for _ in 0..4 {
        let event = bash_result("l3", "cargo test", pass);
        assert_eq!(hook(dir.path(), "claude", event), json!({}));
    }
    // Reading a log full of errors is not running a check.
    for _ in 0..4 {
        let event = bash_result(
            "l4",
            "cat app.log",
            "TypeError: x is undefined\nerror: boom\n",
        );
        assert_eq!(hook(dir.path(), "claude", event), json!({}));
    }
    // A check that exits 0 (piped through tail) still counts.
    let piped = || {
        let event = bash_result("l5", "cargo test 2>&1 | tail -20", &cargo_failure("0.2"));
        hook(dir.path(), "claude", event)
    };
    piped();
    piped();
    assert!(note(&piped()).is_some());

    // The journal records the note's program, never its text.
    let stats = cli(dir.path())
        .args(["stats", "--days", "1"])
        .output()
        .unwrap();
    let stats: Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(stats["loop_notes"], 3, "{stats}");
    assert_eq!(stats["loop_notes_by_program"]["cargo"], 3, "{stats}");
    let journal: String = fs::read_dir(dir.path().join("cache/events"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .collect();
    assert!(!journal.contains("parse::fails"), "{journal}");
}

/// A command can fail while its totals count no failed test: a coverage
/// threshold, an error outside every test. The third time is a loop as well.
#[test]
fn a_failed_command_whose_tests_passed_gets_its_loop_note() {
    let dir = tempfile::tempdir().unwrap();
    for (session, command, output, label) in [
        (
            "c1",
            "pytest --cov",
            "============================= test session starts ==============================\ncollected 4 items\n\nFAIL Required test coverage of 90% not reached. Total coverage: 70.00%\n============================== 4 passed in 0.31s ===============================\n",
            "FAIL Required test coverage",
        ),
        (
            "c2",
            "npx vitest run",
            " RUN  v1.6.0 /work\n\nVitest caught 1 unhandled error during the test run.\nError: database handle leaked\n \u{276f} src/db.ts:12:9\n\n Test Files  2 passed (2)\n      Tests  6 passed (6)\n     Errors  1 error\n",
            "Error: database handle leaked",
        ),
    ] {
        let run = || hook(dir.path(), "claude", failed_bash(session, command, output));
        assert_eq!(run(), json!({}), "{command}");
        assert_eq!(run(), json!({}), "{command}");
        let third = run();
        let text = note(&third).unwrap_or_else(|| panic!("no note for {command}"));
        assert!(text.contains(label), "{text}");
        // Exit 0: the run passed, whatever it printed.
        for _ in 0..4 {
            let event = bash_result(&format!("{session}-ok"), command, output);
            assert_eq!(note(&hook(dir.path(), "claude", event)), None, "{command}");
        }
    }
}

/// The note sits beside a replaced output without changing it, and neither
/// `SCOPELET_LOOPGUARD=0` nor mode off gives one.
#[test]
fn a_loop_note_leaves_the_output_alone_and_can_be_turned_off() {
    let dir = tempfile::tempdir().unwrap();
    let noisy = format!(
        "{}{}",
        "Compiling crate v1.0.0\n".repeat(400),
        cargo_failure("0.3")
    );
    let event = bash_result("n1", "cargo test 2>&1 | tail -500", &noisy);
    let first = hook(dir.path(), "claude", event.clone());
    assert!(note(&first).is_none());
    // The view the second and third calls get is what they get without a note.
    let mut last = json!({});
    for _ in 0..2 {
        last = hook(dir.path(), "claude", event.clone());
    }
    assert!(note(&last).is_some(), "{last}");
    let text = shown(&event, &last, "stdout");
    assert!(text.starts_with("[scopelet v5 "), "{text}");
    let mut plain = last.clone();
    plain["hookSpecificOutput"]
        .as_object_mut()
        .unwrap()
        .remove("additionalContext");
    let quiet = cli(dir.path())
        .env("SCOPELET_LOOPGUARD", "0")
        .args(["hook", "claude"])
        .write_stdin(event.to_string())
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&quiet.stdout).unwrap(),
        plain
    );

    let repeated = |session: &str, env: Option<&str>| {
        let mut last = json!({});
        for _ in 0..3 {
            let mut command = cli(dir.path());
            if let Some(value) = env {
                command.env("SCOPELET_LOOPGUARD", value);
            }
            let event = failed_bash(session, "cargo test", &cargo_failure("1"));
            let out = command
                .args(["hook", "claude"])
                .write_stdin(event.to_string())
                .output()
                .unwrap();
            assert!(out.status.success());
            last = serde_json::from_slice(&out.stdout).unwrap();
        }
        last
    };
    assert_eq!(repeated("n2", Some("0")), json!({}));
    cli(dir.path()).args(["mode", "off"]).assert().success();
    assert_eq!(repeated("n3", None), json!({}));
}

/// A failed Bash call captured from Claude Code 2.1.318: the output is in
/// `error`, after `Exit code N`. Replayed three times it gets the note a live
/// session showed the model.
#[test]
fn the_captured_failure_event_gets_a_note_on_its_third_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    let event: Value =
        serde_json::from_str(include_str!("fixtures/claude_bash_failure.json")).unwrap();
    assert_eq!(event["hook_event_name"], "PostToolUseFailure");
    assert!(event.get("tool_response").is_none());
    assert_eq!(hook(dir.path(), "claude", event.clone()), json!({}));
    assert_eq!(hook(dir.path(), "claude", event.clone()), json!({}));
    assert_eq!(
        hook(dir.path(), "claude", event),
        json!({"hookSpecificOutput":{"hookEventName":"PostToolUseFailure","additionalContext":"Scopelet: the same failure (python3: tests/test_a.py::test_x) appeared 3 times this turn. Re-running will not change it: re-read the failing expectation and test a different hypothesis before editing again."}})
    );
}

/// Install adds PostToolUseFailure for Bash in Claude Code only, and doctor
/// requires it.
#[test]
fn failure_hook_is_installed_for_claude_only() {
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["install", "--agent", "all"])
        .assert()
        .success();
    let path = dir.path().join("claude/settings.json");
    let claude: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(claude["hooks"]["PostToolUseFailure"][0]["matcher"], "Bash");
    let codex: Value =
        serde_json::from_slice(&fs::read(dir.path().join("codex/hooks.json")).unwrap()).unwrap();
    assert!(
        codex["hooks"].get("PostToolUseFailure").is_none(),
        "{codex}"
    );
    let mut older = claude.clone();
    older["hooks"]
        .as_object_mut()
        .unwrap()
        .remove("PostToolUseFailure");
    fs::write(&path, serde_json::to_vec_pretty(&older).unwrap()).unwrap();
    let out = cli(dir.path()).arg("doctor").output().unwrap();
    let doctor: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doctor["integration"]["hosts"][0]["hooks_configured"], false);
}

/// The three TSX components of `bench/fixtures/cat_tsx_components.txt` (the
/// output of `cat` on them), written as files in `dir`: each file starts at
/// its `import React` line.
fn tsx_components(dir: &std::path::Path) -> (String, Vec<(&'static str, String)>) {
    let read = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/bench/fixtures/cat_tsx_components.txt"
    ))
    .unwrap();
    let names = [
        "RatingStars.tsx",
        "ContributionRating.tsx",
        "RatingPanel.tsx",
    ];
    let mut files: Vec<(&str, String)> = Vec::new();
    for line in read.split_inclusive('\n') {
        if line.starts_with("import React") {
            files.push((names[files.len()], String::new()));
        }
        files.last_mut().unwrap().1.push_str(line);
    }
    assert_eq!(files.len(), 3);
    for (name, text) in &files {
        fs::write(dir.join(name), text).unwrap();
    }
    (read, files)
}

fn read_event(dir: &std::path::Path, command: &str, stdout: &str) -> Value {
    let mut event = bash_result(&format!("{command}{}", stdout.len()), command, stdout);
    event["cwd"] = json!(dir);
    event
}

/// Issue 31: a moderate read of several source files (15 KB of TSX) passes
/// through byte-exact, whatever reads the files: an output that is the named
/// files read whole is a file read even when the command line is not one the
/// grammar knows.
#[test]
fn a_moderate_multi_file_source_read_passes_through() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("src");
    fs::create_dir(&work).unwrap();
    let (read, _) = tsx_components(&work);
    assert!(read.len() > 14_000 && read.len() < 16_384, "{}", read.len());
    let names = "RatingStars.tsx ContributionRating.tsx RatingPanel.tsx";
    for command in [
        format!("cat {names}"),
        format!("awk 1 {names}"),
        format!("cd src && awk 1 {names}"),
        format!("echo {names} | xargs cat"),
    ] {
        let cwd = if command.starts_with("cd ") {
            dir.path()
        } else {
            &work
        };
        let event = read_event(cwd, &command, &read);
        assert_eq!(hook(dir.path(), "claude", event), json!({}), "{command}");
    }
    // A host that trimmed the trailing newline still shows the files read.
    let trimmed = read.trim_end();
    let event = read_event(&work, &format!("awk 1 {names}"), trimmed);
    assert_eq!(hook(dir.path(), "claude", event), json!({}));
    // Bytes that are not the files' contents are not a file read: an
    // unrecognized command keeps the generic budget.
    let edited = read.replacen("useCallback", "useMemo", 1);
    let event = read_event(&work, &format!("awk 1 {names}"), &edited);
    let view = shown(&event, &hook(dir.path(), "claude", event.clone()), "stdout");
    assert!(view.len() <= 4096, "{}", view.len());
}

/// A read of several files too large to show whole keeps whole files, each
/// labelled with its name and lines, and names every line left out by file
/// and range, instead of scattered unlabelled lines.
#[test]
fn a_large_multi_file_read_keeps_whole_files_named() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut files) = tsx_components(dir.path());
    let generated: String = (0..900)
        .map(|i| format!("export const MESSAGE_{i:04} = \"message number {i}\";\n"))
        .collect();
    fs::write(dir.path().join("messages.ts"), &generated).unwrap();
    files.insert(1, ("messages.ts", generated));
    let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    let read: String = files.iter().map(|(_, text)| text.as_str()).collect();
    assert!(read.len() > 32 * 1024, "{}", read.len());
    let event = read_event(dir.path(), &format!("cat {}", names.join(" ")), &read);
    let view = shown(&event, &hook(dir.path(), "claude", event.clone()), "stdout");
    assert!(view.len() <= 16 * 1024, "{}", view.len());
    let mut lines = view.lines();
    assert!(lines.next().unwrap().contains(" omitted="), "{view}");
    let body: Vec<&str> = lines.collect();
    // Every block is a whole file or a file's first lines, labelled
    // `name:1-k`, and what is left out is `name:a-b omitted`.
    let mut i = 0;
    for (name, text) in &files {
        let total = text.lines().count();
        let mut kept = 0;
        if let Some(range) = body[i].strip_prefix(&format!("{name}:1-")) {
            kept = range.parse::<usize>().unwrap();
            for (shown, line) in body[i + 1..=i + kept].iter().zip(text.lines()) {
                assert_eq!(shown.strip_prefix(' '), Some(line), "{name}");
            }
            i += kept + 1;
        }
        if kept < total {
            assert_eq!(body[i], format!("{name}:{}-{total} omitted", kept + 1));
            i += 1;
        }
    }
    assert_eq!(i, body.len(), "{view}");
    // The three components fit whole; the long generated file does not.
    for (name, text) in files.iter().filter(|(name, _)| name.ends_with(".tsx")) {
        let label = format!("{name}:1-{}", text.lines().count());
        assert!(body.contains(&label.as_str()), "{label} in {view}");
    }
    assert!(view.contains("messages.ts:"), "{view}");
    assert!(view.contains(" omitted\n"), "{view}");
    assert_eq!(recovered(dir.path(), &view), read.as_bytes());
}

/// Issue 31: a `gh ... --json` answer of a few KB stays intact; a cut string
/// field hid the body the agent was asked to review.
#[test]
fn a_small_json_document_is_never_cut() {
    let dir = tempfile::tempdir().unwrap();
    let json = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/bench/fixtures/gh_pr_view_json.txt"
    ))
    .unwrap();
    assert!(json.len() > 4096 && json.len() <= compress::JSON_SMALL);
    let command =
        "gh pr view 412 --json author,body,comments,files,labels,number,reviews,state,title";
    let event = bash_result("gh", command, &json);
    assert_eq!(hook(dir.path(), "claude", event), json!({}));
    let kept = compress::automatic_decision(json.as_bytes(), Some(dir.path().into()), None, None)
        .unwrap()
        .0;
    assert_eq!(kept.as_ref(), json.as_bytes());
    // A larger document is still compressed to the default budget.
    let large = format!("[{json},{json}]");
    let view = compress::automatic_decision(large.as_bytes(), Some(dir.path().into()), None, None)
        .unwrap()
        .0;
    assert!(view.len() <= compress::DEFAULT_BUDGET, "{}", view.len());
}

/// Parsing keeps the last value of a repeated key. A view made from the
/// parsed document cannot show the others, so it is made from the text.
#[test]
fn a_repeated_json_key_never_loses_a_value_in_a_complete_view() {
    let dir = tempfile::tempdir().unwrap();
    let row = |i: usize| match i {
        120 => r#"{"id":120,"state":"failed","note":"a \"b\": c","state":"ok"}"#.to_owned(),
        _ => format!(r#"{{"id":{i},"state":"ok","note":"a \\ : c"}}"#),
    };
    let rows: Vec<String> = (0..240).map(row).collect();
    let array = format!("[\n{}\n]\n", rows.join(",\n"));
    for raw in [array, rows.join("\n") + "\n"] {
        let text = String::from_utf8(automatic(raw.as_bytes(), dir.path(), 8192)).unwrap();
        assert_ne!(text, raw);
        assert!(!text.starts_with("[scopelet v5 ") || !first(&text).contains("complete"));
        // The value that parsing drops is what this output is read for.
        assert!(text.contains(&row(120)), "{text}");
        let store = Store::open(Some(dir.path().join("cache"))).unwrap();
        let artifact = store.resolve(view_id(&text)).unwrap();
        let data = store.dataset(&artifact).unwrap();
        assert_eq!(data.records[0].text, raw);
    }
    // The same rows without a repeated key are a table, as before.
    let rows: Vec<String> = (0..240).filter(|i| *i != 120).map(row).collect();
    let raw = rows.join("\n");
    let text = String::from_utf8(automatic(raw.as_bytes(), dir.path(), 8192)).unwrap();
    assert!(text.contains("\ntable "), "{text}");

    // A small document is whole or not a view at all, this one included.
    let small = format!(
        "{{\n{}\n}}\n",
        vec!["  \"key\": \"some value\""; 120].join(",\n")
    );
    assert!((2049..8192).contains(&small.len()), "{}", small.len());
    let text = String::from_utf8(automatic(small.as_bytes(), dir.path(), 4096)).unwrap();
    assert!(
        text == small || first(&text).ends_with(" complete]"),
        "{text}"
    );
}

/// The first line of a view.
fn first(text: &str) -> &str {
    text.lines().next().unwrap()
}

#[test]
fn a_query_says_when_a_repeated_json_key_dropped_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let (once, twice) = (
        r#"{"a":1,"b":{"c":":"}}"#,
        r#"{"a":1,"b":{"c":1,"c":2,"c":3}}"#,
    );
    let query = |format: &str, text: &str, more: &[&str]| {
        let file = dir.path().join("rows");
        fs::write(&file, text).unwrap();
        let args = [
            "query",
            "--file",
            file.to_str().unwrap(),
            "--format",
            format,
        ];
        let output = cli(dir.path()).args(args).args(more).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    for (format, plain, repeated) in [
        (
            "jsonl",
            format!("{once}\n\n{once}"),
            format!("{once}\n\n{twice}"),
        ),
        (
            "json",
            format!("[{once},{once}]"),
            format!("[{once},{twice}]"),
        ),
    ] {
        // A streamed count, and records as they are.
        for more in [&["--count"][..], &[]] {
            let compact = [more, &["--output", "compact"]].concat();
            let view = query(format, &plain, &compact);
            assert!(first(&view).ends_with(" complete]"), "{view}");
            let view = query(format, &repeated, &compact);
            assert!(!first(&view).contains("complete]"), "{view}");
            assert!(first(&view).contains(" abridged=2;"), "{view}");

            let view: Value = serde_json::from_str(&query(format, &plain, more)).unwrap();
            assert_eq!(view["scan_complete"], true, "{view}");
            let view: Value = serde_json::from_str(&query(format, &repeated, more)).unwrap();
            assert_eq!(view["scan_complete"], false, "{view}");
            let id = view["artifact"].as_str().unwrap();
            let args = ["expand", id, "--manifest"];
            let output = cli(dir.path()).args(args).output().unwrap();
            let manifest: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(manifest["skipped"]["repeated_keys"], 2, "{manifest}");
        }
    }
}

#[test]
fn a_hook_keeps_its_originals_in_the_cache_directory_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    // As the process sees its own directory: macOS names it /var, a link to
    // /private/var.
    let given = dir.path().canonicalize().unwrap().join("given cache");
    let hook = |agent: &str, event: Value| -> Value {
        let output = cli(dir.path())
            // Relative: the agent that expands a view may be elsewhere.
            .current_dir(dir.path())
            .args(["--cache-dir", "given cache", "hook", agent])
            .write_stdin(event.to_string())
            .output()
            .unwrap();
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let raw: String = (0..900).map(|i| format!("unit {i} ready\n")).collect();
    let bash = |command: &str, name: &str| {
        json!({"session_id":"s","hook_event_name":name,"tool_name":"Bash","tool_input":{"command":command},
            "tool_response":{"stdout":raw,"stderr":"","interrupted":false,"isImage":false}})
    };
    let shown = |out: &Value| {
        let stdout = &out["hookSpecificOutput"]["updatedToolOutput"]["stdout"];
        stdout
            .as_str()
            .unwrap_or_else(|| panic!("{out}"))
            .to_owned()
    };
    let expand = |id: &str| {
        let output = cli(dir.path())
            .args([
                "--cache-dir",
                given.to_str().unwrap(),
                "expand",
                id,
                "--find",
                "unit 777 ",
            ])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    // A view, the reference that replaces the same output, OpenCode's view.
    let view = shown(&hook("claude", bash("./list", "PostToolUse")));
    assert!(expand(view_id(&view)).contains("unit 777 ready"));
    let repeat = shown(&hook("claude", bash("./list", "PostToolUse")));
    assert!(repeat.contains(" repeat: "), "{repeat}");
    assert!(expand(view_id(&repeat)).contains("unit 777 ready"));
    let event = json!({"hook_event_name":"ToolOutput","tool_name":"Bash",
        "tool_input":{"command":"./list"},"tool_response":{"output":raw}});
    let view = hook("opencode", event);
    assert!(expand(view_id(view["output"].as_str().unwrap())).contains("unit 777 ready"));

    // What Codex runs instead, and how to recover, name the directory.
    let flag = format!("--cache-dir '{}'", given.display());
    let out = hook("codex", bash("cargo test", "PreToolUse"));
    let command = out["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap();
    assert!(command.contains(&flag), "{command}");
    for name in ["SessionStart", "SubagentStart"] {
        let out = hook(
            "claude",
            json!({"session_id":"s","hook_event_name":name,"source":"startup"}),
        );
        let text = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(text.contains(&flag), "{text}");
    }
    let out = hook("opencode", json!({"hook_event_name":"SystemPrompt"}));
    assert!(out["system"].as_str().unwrap().contains(&flag), "{out}");

    // Its journal is there too (a small output and a loop note included),
    // and nothing is written where the environment points.
    let small = json!({"session_id":"s","hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"true"},
        "tool_response":{"stdout":"ok","stderr":"","interrupted":false,"isImage":false}});
    hook("claude", small);
    let failed = json!({"session_id":"s","hook_event_name":"PostToolUseFailure","tool_name":"Bash","tool_input":{"command":"cargo test"},
        "error":"Exit code 101\n---- tests::a stdout ----\nthread 'tests::a' panicked at src/a.rs:1:1:\nno\ntest result: FAILED. 0 passed; 1 failed;"});
    for _ in 0..3 {
        hook("claude", failed.clone());
    }
    let output = cli(dir.path())
        .args(["--cache-dir", given.to_str().unwrap(), "stats"])
        .output()
        .unwrap();
    let stats: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stats["pass_through"]["small"], 1, "{stats}");
    assert_eq!(stats["loop_notes"], 1, "{stats}");
    assert!(!dir.path().join("cache").exists());
}

/// Whatever fails inside Scopelet, the reader gets what the command printed
/// and the caller its exit code: a panic once left an empty output and status
/// 134 (a release build aborts on one).
#[test]
fn a_panic_shows_the_original_output_and_the_exit_code_of_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let out: String = (0..400).map(|i| format!("out line {i}\n")).collect();
    let err: String = (0..400).map(|i| format!("err line {i}\n")).collect();
    fs::write(dir.path().join("out"), &out).unwrap();
    fs::write(dir.path().join("err"), &err).unwrap();
    let run = |panic: &str| {
        cli(dir.path())
            .current_dir(dir.path())
            .env("SCOPELET_TEST_PANIC", panic)
            .args([
                "run",
                "--auto",
                "--",
                "sh",
                "-c",
                "cat out; cat err >&2; exit 3",
            ])
            .output()
            .unwrap()
    };
    let view = run("");
    assert!(view.stdout.starts_with(b"[scopelet v5 "), "{view:?}");
    // In the first stream: both are passed through. In the second: the view
    // of the first stands, written once.
    for (panic, stdout) in [("out line", out.as_bytes()), ("err line", &view.stdout)] {
        let output = run(panic);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert!(output.stdout == stdout, "{panic}: {output:?}");
        assert!(output.stderr == err.as_bytes(), "{panic}: {output:?}");
    }
    let output = cli(dir.path())
        .env("SCOPELET_TEST_PANIC", "out line")
        .arg("compress")
        .write_stdin(out.clone())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        output.stdout == out.as_bytes() && output.stderr.is_empty(),
        "{output:?}"
    );
    // A hook answers that it has nothing to change.
    let output = cli(dir.path())
        .env("SCOPELET_TEST_PANIC", "out line")
        .args(["hook", "claude"])
        .write_stdin(bash_result("p", "make", &out).to_string())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"{}\n", "{output:?}");
}

/// Once a command ran, its output is shown and its exit code returned, even
/// when its reader is gone, the cache breaks or the parent ignores its
/// children: each of these once ended in status 2 or 134 with a stream lost.
#[cfg(unix)]
#[test]
fn nothing_that_fails_after_a_command_ran_loses_its_output_or_exit_code() {
    use std::process::{Command as Process, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let scopelet = || {
        let mut command = Process::new(assert_cmd::cargo::cargo_bin!("scopelet"));
        command
            .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
            .env("SCOPELET_CACHE_DIR", &cache)
            .env("CACHE", &cache)
            .stdin(Stdio::null());
        command
    };
    let closed = || std::io::pipe().unwrap().1;
    let script = "echo shown; echo reason >&2; exit 3";

    // `scopelet run ... | head -0`: stderr and the status still count.
    let output = scopelet()
        .args(["run", "--auto", "--", "sh", "-c", script])
        .stdout(closed())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(output.stderr, b"reason\n", "{output:?}");
    // The same with nobody reading stderr, where Scopelet has a word to say.
    for (args, code) in [
        (vec!["run", "--auto", "--", "scopelet-no-such-program"], 127),
        (
            vec!["run", "--auto", "--timeout", "1", "--", "sleep", "30"],
            124,
        ),
        (vec!["query", "--file", "no-such-file"], 2),
    ] {
        let status = scopelet().args(&args).stderr(closed()).status().unwrap();
        assert_eq!(status.code(), Some(code), "{args:?}");
    }

    // A parent that ignores SIGCHLD leaves no status to wait for.
    let mut parent = Process::new("sh");
    parent
        .args(["-c", "trap '' CHLD; exec \"$0\" \"$@\""])
        .arg(assert_cmd::cargo::cargo_bin!("scopelet"))
        .args(["run", "--auto", "--", "sh", "-c", script])
        .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
        .env("SCOPELET_CACHE_DIR", &cache);
    let output = parent.output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(output.stdout, b"shown\n", "{output:?}");

    // The cache goes away while the command runs: `run` has no view to give.
    let breaks = format!("rm -rf \"$CACHE\"; echo x > \"$CACHE\"; {script}");
    for output in [["--output", "json"], ["--output", "compact"]] {
        let _ = fs::remove_file(&cache);
        let output = scopelet()
            .arg("run")
            .args(output)
            .args(["--", "sh", "-c", &breaks])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert_eq!(output.stdout, b"shown\n", "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.starts_with("reason\n{\"error\":"), "{stderr}");
    }
}

/// More than Scopelet compresses is passed on whole, not refused.
#[test]
fn compress_passes_on_an_input_over_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let raw = "one more line\n".repeat((33 << 20) / 14);
    let output = cli(dir.path())
        .arg("compress")
        .write_stdin(raw.clone())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.status);
    assert!(
        output.stdout == raw.as_bytes(),
        "{} bytes",
        output.stdout.len()
    );
}

/// A reader that left wants no more; a disk that is full is another matter:
/// the output is lost, and only the error and the status can say so.
#[cfg(unix)]
#[test]
fn output_that_could_not_be_written_is_not_a_success() {
    let dir = tempfile::tempdir().unwrap();
    for (own, expected) in [(0, 2), (3, 3)] {
        let shown = fs::File::create(dir.path().join("shown")).unwrap();
        let script = format!("echo shown; echo reason >&2; exit {own}");
        // No file may grow: every write to one fails, as on a full disk.
        let output = std::process::Command::new("sh")
            .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$0\" \"$@\""])
            .arg(assert_cmd::cargo::cargo_bin!("scopelet"))
            .args(["run", "--auto", "--", "sh", "-c", &script])
            .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
            .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
            .stdout(shown)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(expected), "{stderr}");
        assert!(
            stderr.contains("reason\n") && stderr.contains("{\"error\":\"write output: "),
            "{stderr}"
        );
    }
}

/// Passing on an input without end still stops when it is told to.
#[cfg(unix)]
#[test]
fn compress_stops_when_terminated_while_it_passes_its_input_on() {
    use std::io::Write;
    use std::process::{Command as Process, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let mut child = Process::new(assert_cmd::cargo::cargo_bin!("scopelet"))
        .arg("compress")
        .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
        .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mebibyte = "one more line\n".repeat((1 << 20) / 14);
    for _ in 0..40 {
        input.write_all(mebibyte.as_bytes()).unwrap();
    }
    // SAFETY: signals the child just started, which has not been waited for.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    for _ in 0..40 {
        if input.write_all(mebibyte.as_bytes()).is_err() {
            break;
        }
    }
    drop(input);
    assert_eq!(child.wait().unwrap().code(), Some(130));
}

/// A preview is known by its marker too: it is never remembered as an output
/// the conversation was shown.
#[test]
fn a_marked_preview_is_never_a_repeat() {
    let dir = tempfile::tempdir().unwrap();
    let preview = format!(
        "<persisted-output>\n{}</persisted-output>",
        "preview\n".repeat(400)
    );
    for _ in 0..2 {
        let event = bash_result("marked-preview", "grep x y", &preview);
        assert_eq!(hook(dir.path(), "claude", event), json!({}));
    }
}
