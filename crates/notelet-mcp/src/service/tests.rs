//! `service` over scratch directories and a `systemctl` that only remembers
//! what it was asked.

use std::collections::BTreeMap;
use std::sync::Mutex;

use chrono::DateTime;
use notelet_core::{NotePath, Space, SpaceId, SpaceName};

use super::*;
use crate::files::scratch;
use crate::watch::secret::SecretKind;
use crate::watch::state::{
    Conflict, Failures, LastRound, Record, SpaceRecord, Stat, Tally, LISTED_FAILURES,
};

const BINARY: &str = "/opt/bin/notelet-mcp";

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Vec<String>>>,
    /// The verb whose calls fail.
    failing: Option<&'static str>,
    /// What `show` says of the unit, when not `loaded`.
    load_state: Option<&'static str>,
}

impl Fake {
    fn lines(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|args| command_line(args))
            .collect()
    }
}

impl Systemctl for Fake {
    fn run(&self, args: &[String]) -> io::Result<Ran> {
        self.calls.lock().unwrap().push(args.to_vec());
        let verb = args.first().map(String::as_str);
        let load_state = self.load_state.unwrap_or("loaded");
        Ok(Ran {
            success: verb != self.failing,
            status: "exit status: 0".into(),
            stdout: format!("LoadState={load_state}\nActiveState=active\nSubState=running\n"),
            stderr: String::new(),
        })
    }
}

/// A shell with its own home and a file root under `dir`.
fn shell(dir: &Path, root: &str) -> ShellEnv {
    let root = dir.join(root);
    std::fs::create_dir_all(&root).unwrap();
    ShellEnv {
        variables: BTreeMap::from([
            (REMOTE_URL, "http://127.0.0.1:1/mcp".into()),
            (TOKEN_FILE, dir.join("token").into()),
            (FILE_ROOT, root.into()),
            (STATE_HOME, dir.join("state").into()),
        ]),
        home: Some(dir.join("home").into()),
        ..ShellEnv::default()
    }
}

fn name(raw: &str) -> ServiceName {
    ServiceName::parse(raw).unwrap()
}

fn watch_words() -> Vec<String> {
    ["--include", "notes/*", "--ext", "md"]
        .map(String::from)
        .to_vec()
}

fn install(service: &str, print: bool) -> ServiceCmd {
    ServiceCmd::Install {
        name: name(service),
        print,
        watch: watch_words(),
    }
}

fn uninstall(service: &str, print: bool) -> ServiceCmd {
    ServiceCmd::Uninstall {
        name: name(service),
        print,
    }
}

fn status_of(service: Option<&str>) -> ServiceCmd {
    ServiceCmd::Status {
        name: service.map(name),
    }
}

/// Run a command and give what it printed.
fn ran(cmd: ServiceCmd, env: &ShellEnv, fake: &Fake) -> anyhow::Result<String> {
    let mut out = Vec::new();
    run(cmd, env, OsStr::new(BINARY), fake, &mut out)?;
    Ok(String::from_utf8(out)?)
}

/// The spec of a `watch` with `words`, made from `env` under `binary`.
fn spec_of(binary: &str, words: &[&str], env: &ShellEnv) -> Result<UnitSpec, Refusal> {
    let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    UnitSpec::new(OsStr::new(binary), &words, env)
}

fn unit_path(env: &ShellEnv, service: &str) -> PathBuf {
    unit_dir(env).unwrap().join(name(service).unit())
}

/// Where `watch` with the values of `env` keeps its record.
fn record_path(env: &ShellEnv) -> PathBuf {
    let root = std::fs::canonicalize(&env.variables[FILE_ROOT]).unwrap();
    let url = env.variables[REMOTE_URL].to_str().unwrap();
    let state_home = env.variables.get(STATE_HOME).map(OsString::as_os_str);
    let dir = state_dir(url, &root, state_home, None).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    RecordFile::unlocked(&dir).path().to_path_buf()
}

fn save_record(env: &ShellEnv, record: &Record) {
    RecordFile::save(&record_path(env), &record.encode().unwrap()).unwrap();
}

fn write_record(env: &ShellEnv, created: u64) {
    let record = Record {
        sent: None,
        last: Some(LastRound {
            at: DateTime::from_timestamp(0, 0).unwrap(),
            tally: Tally {
                created,
                skipped: BTreeMap::new(),
                ..Tally::default()
            },
        }),
    };
    save_record(env, &record);
}

#[test]
fn a_rendered_unit_reads_back_as_it_was() {
    let odd = r#"a b %h $HOME "q" c\d *"#;
    let env = ShellEnv {
        variables: BTreeMap::from([
            (REMOTE_URL, format!("https://host.invalid/{odd}").into()),
            (TOKEN_FILE, format!("/t/{odd}").into()),
            (FILE_ROOT, format!("/r/{odd}").into()),
            (STATE_HOME, format!("/s/{odd}").into()),
            (LOG, odd.into()),
        ]),
        ..ShellEnv::default()
    };
    // `$` is refused in the path of the binary, not in the arguments
    let binary = format!("/b/{}", odd.replace('$', ""));
    let spec = spec_of(&binary, &["--include", odd, "--ext", "md"], &env).unwrap();
    assert_eq!(read_back(&render(&spec)), Some(spec));
}

#[test]
fn a_watch_that_runs_one_round_is_refused() {
    let dir = scratch("service-one-round");
    let env = shell(&dir, "root");
    for flag in ["--once", "--dry-run"] {
        let made = spec_of(BINARY, &["--include", "notes/*", "--ext", "md", flag], &env);
        assert!(matches!(made, Err(Refusal::OneRound)), "{flag}: {made:?}");
    }
}

#[test]
fn include_and_ext_that_watch_refuses_are_refused_at_install() {
    let dir = scratch("service-select");
    let env = shell(&dir, "root");
    for (include, ext) in [("/notes/*", "md"), ("notes/**", "md"), ("notes/*", ".md")] {
        let made = spec_of(BINARY, &["--include", include, "--ext", ext], &env);
        assert!(
            matches!(made, Err(Refusal::Watch(_))),
            "{include} {ext}: {made:?}"
        );
    }
}

#[test]
fn a_binary_path_with_a_dollar_is_refused() {
    let dir = scratch("service-dollar");
    let env = shell(&dir, "root");
    let made = spec_of(
        "/opt/$x/notelet-mcp",
        &["--include", "notes/*", "--ext", "md"],
        &env,
    );
    assert!(matches!(made, Err(Refusal::DollarInBinary)), "{made:?}");
}

#[test]
fn variables_the_shell_has_not_are_unset_for_the_service() {
    let dir = scratch("service-unset");
    let mut env = shell(&dir, "root");
    let words = ["--include", "notes/*", "--ext", "md"];

    env.variables.insert(LOG, "debug".into());
    let spec = spec_of(BINARY, &words, &env).unwrap();
    let unit = render(&spec);
    assert!(
        unit.contains(
            "\nUnsetEnvironment=DATABASE_URL NOTELET_DATABASE_URL NOTELET_REMOTE_TOKEN \
             NOTELET_SPACE\n"
        ),
        "{unit}"
    );
    assert_eq!(read_back(&unit), Some(spec));

    for name in [TOKEN_FILE, STATE_HOME, LOG] {
        env.variables.remove(name);
    }
    let spec = spec_of(BINARY, &words, &env).unwrap();
    let unit = render(&spec);
    assert!(
        unit.contains(
            "\nUnsetEnvironment=NOTELET_REMOTE_TOKEN_FILE XDG_STATE_HOME RUST_LOG DATABASE_URL \
             NOTELET_DATABASE_URL NOTELET_REMOTE_TOKEN NOTELET_SPACE\n"
        ),
        "{unit}"
    );
    assert_eq!(read_back(&unit), Some(spec));
}

#[test]
fn values_a_unit_must_not_hold_are_refused() {
    let dir = scratch("service-refused");
    let cases = [
        (
            REMOTE_URL,
            "http://user:throwaway@host.invalid/mcp",
            "user information",
        ),
        (
            REMOTE_URL,
            "http:///user:throwaway@host.invalid/mcp",
            "has no host",
        ),
        (
            REMOTE_URL,
            "http://\\/user:throwaway@host.invalid/mcp",
            "has no host",
        ),
        (
            TOKEN_FILE,
            "token",
            "NOTELET_REMOTE_TOKEN_FILE must be an absolute path",
        ),
        (
            FILE_ROOT,
            "root",
            "NOTELET_FILE_ROOT must be an absolute path",
        ),
        (LOG, "info\ndebug", "control character"),
    ];
    for (variable, value, said) in cases {
        let mut env = shell(&dir, "root");
        env.variables.insert(variable, value.into());
        let err = format!(
            "{:#}",
            ran(install("notes", false), &env, &Fake::default()).unwrap_err()
        );
        assert!(err.contains(said), "{value}: {err}");
        assert!(!err.contains("throwaway"), "{err}");
        assert!(!unit_path(&env, "notes").exists(), "{value}");
    }
}

#[test]
fn a_unit_is_compared_as_one_of_three() {
    let dir = scratch("service-compare");
    let env = shell(&dir, "root");
    let spec = spec_of(BINARY, &["--include", "notes/*", "--ext", "md"], &env).unwrap();
    let unit = render(&spec);
    assert_eq!(
        compare(unit.as_bytes(), OsStr::new(BINARY)),
        UnitState::Matches(spec.clone())
    );
    assert_eq!(
        compare(unit.as_bytes(), OsStr::new("/elsewhere/notelet-mcp")),
        UnitState::OtherBinary(spec)
    );
    let edited = unit.replace("RestartSec=30", "RestartSec=5");
    assert_eq!(
        compare(edited.as_bytes(), OsStr::new(BINARY)),
        UnitState::EditedByHand
    );
    assert_eq!(
        compare(b"\xff", OsStr::new(BINARY)),
        UnitState::EditedByHand
    );
}

#[test]
fn status_matches_after_install_from_any_shell() {
    let dir = scratch("service-match");
    let env = shell(&dir, "root");
    let fake = Fake::default();
    ran(install("notes", false), &env, &fake).unwrap();
    write_record(&env, 3);

    let first = ran(status_of(Some("notes")), &env, &fake).unwrap();
    assert!(first.contains("unit: matches"), "{first}");

    let other = ShellEnv {
        variables: BTreeMap::from([
            (REMOTE_URL, "http://127.0.0.1:2/mcp".into()),
            (TOKEN_VALUE, "throwaway".into()),
            (FILE_ROOT, "/nowhere".into()),
            (STATE_HOME, "/nowhere".into()),
            (LOG, "debug".into()),
        ]),
        home: env.home.clone(),
        ..ShellEnv::default()
    };
    assert_eq!(ran(status_of(Some("notes")), &other, &fake).unwrap(), first);
}

#[test]
fn two_services_each_see_their_own_record() {
    let dir = scratch("service-two");
    let one = shell(&dir, "one");
    let two = shell(&dir, "two");
    let fake = Fake::default();
    ran(install("one", false), &one, &fake).unwrap();
    ran(install("two", false), &two, &fake).unwrap();
    write_record(&one, 3);
    write_record(&two, 7);

    let all = ran(status_of(None), &one, &fake).unwrap();
    let (first, second) = all.split_once("notelet-watch-two.service").unwrap();
    assert!(first.contains("created 3,"), "{all}");
    assert!(second.contains("created 7,"), "{all}");
}

#[test]
fn an_error_of_one_item_leaves_the_rest_of_status_told() {
    let dir = scratch("service-partial");
    let one = shell(&dir, "one");
    let two = shell(&dir, "two");
    let installing = Fake::default();
    ran(install("one", false), &one, &installing).unwrap();
    ran(install("two", false), &two, &installing).unwrap();
    std::fs::write(record_path(&one), "{").unwrap();
    write_record(&two, 7);

    let fake = Fake {
        failing: Some("show"),
        ..Fake::default()
    };
    let mut out = Vec::new();
    let err = run(status_of(None), &one, OsStr::new(BINARY), &fake, &mut out).unwrap_err();
    let (out, err) = (String::from_utf8(out).unwrap(), format!("{err:#}"));

    let (first, second) = out.split_once("notelet-watch-two.service").unwrap();
    assert!(first.contains("unit: matches"), "{out}");
    assert!(second.contains("unit: matches"), "{out}");
    assert!(second.contains("created 7,"), "{out}");
    assert!(
        err.contains("notelet-watch-one.service: last round"),
        "{err}"
    );
    assert!(err.contains("cannot be used"), "{err}");
    assert!(err.contains("notelet-watch-two.service: state"), "{err}");
}

#[test]
fn status_lists_what_is_stopped() {
    let dir = scratch("service-stopped");
    let env = shell(&dir, "root");
    let fake = Fake::default();
    ran(install("notes", false), &env, &fake).unwrap();

    let stopped = |why| Entry::Stopped {
        base: None,
        stat: Stat {
            modified_ns: 0,
            changed_ns: 0,
            size: 0,
        },
        why,
        checked_at: DateTime::from_timestamp(0, 0).unwrap(),
    };
    let record = Record {
        sent: Some(SpaceRecord {
            space: Space {
                id: SpaceId::new(1),
                name: SpaceName::parse("alpha").unwrap(),
            },
            paths: BTreeMap::from([
                (
                    NotePath::parse("notes/gone.md").unwrap(),
                    stopped(Why::Conflict(Conflict::Deleted)),
                ),
                (
                    NotePath::parse("notes/key.md").unwrap(),
                    stopped(Why::Held {
                        kind: SecretKind::GithubToken,
                    }),
                ),
            ]),
        }),
        last: Some(LastRound {
            at: DateTime::from_timestamp(0, 0).unwrap(),
            tally: Tally {
                space_changed: true,
                ..Tally::default()
            },
        }),
    };
    save_record(&env, &record);

    let status = ran(status_of(Some("notes")), &env, &fake).unwrap();
    for said in [
        "stopped: the remote is in another space",
        "conflict: notes/gone.md (the note was deleted)",
        "held: notes/key.md (GitHub token)",
        "journalctl --user -u notelet-watch-notes.service",
    ] {
        assert!(status.contains(said), "{said}: {status}");
    }
}

#[test]
fn status_lists_what_failed() {
    let dir = scratch("service-failed");
    let env = shell(&dir, "root");
    let fake = Fake::default();
    ran(install("notes", false), &env, &fake).unwrap();

    let mut failures = Failures::default();
    for n in 0..LISTED_FAILURES + 2 {
        failures.push(&format!("notes/{n}.md"), "storage: down");
    }
    let record = Record {
        sent: None,
        last: Some(LastRound {
            at: DateTime::from_timestamp(0, 0).unwrap(),
            tally: Tally {
                failures,
                ..Tally::default()
            },
        }),
    };
    save_record(&env, &record);

    let status = ran(status_of(Some("notes")), &env, &fake).unwrap();
    for said in [
        "failed 102)",
        "failed: notes/0.md (storage: down)",
        "failed: notes/99.md (storage: down)",
        "failed, not listed: 2",
    ] {
        assert!(status.contains(said), "{said}: {status}");
    }
    assert!(!status.contains("notes/100.md"), "{status}");
}

#[test]
fn a_unit_the_manager_does_not_know_is_said() {
    let dir = scratch("service-unloaded");
    let env = shell(&dir, "root");
    ran(install("notes", false), &env, &Fake::default()).unwrap();

    let known = ran(status_of(Some("notes")), &env, &Fake::default()).unwrap();
    assert!(!known.contains("does not know this unit"), "{known}");
    let fake = Fake {
        load_state: Some("not-found"),
        ..Fake::default()
    };
    let unknown = ran(status_of(Some("notes")), &env, &fake).unwrap();
    assert!(unknown.contains("does not know this unit"), "{unknown}");
}

#[test]
fn a_token_value_without_a_file_writes_no_unit() {
    let dir = scratch("service-token");
    let mut env = shell(&dir, "root");
    env.variables.remove(TOKEN_FILE);
    env.variables
        .insert(TOKEN_VALUE, "throwaway-token-value".into());
    let fake = Fake::default();
    let err = format!(
        "{:#}",
        ran(install("notes", false), &env, &fake).unwrap_err()
    );
    assert!(err.contains("NOTELET_REMOTE_TOKEN_FILE"), "{err}");
    assert!(!err.contains("throwaway-token-value"), "{err}");
    assert!(!unit_path(&env, "notes").exists());
    assert!(fake.lines().is_empty());
}

#[test]
fn a_unit_stays_when_disable_fails() {
    let dir = scratch("service-disable");
    let env = shell(&dir, "root");
    ran(install("notes", false), &env, &Fake::default()).unwrap();
    let fake = Fake {
        failing: Some("disable"),
        ..Fake::default()
    };
    let err = ran(uninstall("notes", false), &env, &fake).unwrap_err();
    assert!(err.to_string().contains("disable --now"), "{err}");
    assert!(unit_path(&env, "notes").exists());
    assert_eq!(fake.lines().len(), 1);
}

#[test]
fn print_writes_nothing_and_says_what_would_be_done() {
    let dir = scratch("service-print");
    let env = shell(&dir, "root");
    let fake = Fake::default();

    let printed = ran(install("notes", true), &env, &fake).unwrap();
    assert!(!unit_path(&env, "notes").exists());
    assert!(fake.lines().is_empty());
    ran(install("notes", false), &env, &fake).unwrap();
    let unit = std::fs::read_to_string(unit_path(&env, "notes")).unwrap();
    assert!(printed.contains(&unit), "{printed}");
    assert_eq!(runs(&printed), fake.lines());

    let removing = Fake::default();
    let printed = ran(uninstall("notes", true), &env, &removing).unwrap();
    assert!(unit_path(&env, "notes").exists());
    assert!(removing.lines().is_empty());
    ran(uninstall("notes", false), &env, &removing).unwrap();
    assert!(!unit_path(&env, "notes").exists());
    assert_eq!(runs(&printed), removing.lines());
}

/// The commands a `--print` listed.
fn runs(printed: &str) -> Vec<String> {
    printed
        .lines()
        .filter_map(|l| l.strip_prefix("run "))
        .map(String::from)
        .collect()
}

#[test]
fn a_unit_changed_by_hand_is_told_apart() {
    let dir = scratch("service-edited");
    let env = shell(&dir, "root");
    let fake = Fake::default();
    ran(install("notes", false), &env, &fake).unwrap();
    let path = unit_path(&env, "notes");
    let unit = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, unit.replace("RestartSec=30", "RestartSec=5")).unwrap();

    let status = ran(status_of(Some("notes")), &env, &fake).unwrap();
    assert!(status.contains("unit: edited by hand"), "{status}");
}

#[test]
fn a_missing_record_and_an_unreadable_one_are_told_apart() {
    let dir = scratch("service-record");
    let env = shell(&dir, "root");
    let fake = Fake::default();
    ran(install("notes", false), &env, &fake).unwrap();

    let status = ran(status_of(Some("notes")), &env, &fake).unwrap();
    assert!(status.contains("last round: none yet"), "{status}");

    std::fs::write(record_path(&env), "{").unwrap();
    let err = format!(
        "{:#}",
        ran(status_of(Some("notes")), &env, &fake).unwrap_err()
    );
    assert!(err.contains("cannot be used"), "{err}");
}
