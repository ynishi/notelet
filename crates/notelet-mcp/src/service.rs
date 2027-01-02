//! `notelet-mcp service`: keep `watch` ([`crate::watch`]) running as a systemd
//! user service.
//!
//! ```text
//! notelet-mcp service install   --name <name> [--print] -- <arguments of watch>
//! notelet-mcp service status    [--name <name>]
//! notelet-mcp service uninstall --name <name> [--print]
//!
//! install   ─ UnitSpec ─ render ──▶ unit file ─ systemctl --user ──▶ watch
//! status    ─ unit file ─ read_back ──▶ UnitSpec ─┬ compared with render
//!                                                 ├ where the record is ──▶ last round
//!                                                 └ systemctl --user show
//! uninstall ─ stop ──▶ unit file removed (notes and record stay)
//! ```
//!
//! **Linux (systemd) only.** Elsewhere every command is an error; run
//! `notelet-mcp watch` in the foreground there.
//!
//! `--name` is `[a-z0-9-]{1,32}` and names the unit
//! `notelet-watch-<name>.service`, kept in `$XDG_CONFIG_HOME/systemd/user/`
//! (else `$HOME/.config/systemd/user/`), mode 0600. It is a label, made so
//! that there can be one service per space; it need not be the space's name.
//!
//! # What a unit holds
//!
//! Everything in a unit is one [`UnitSpec`]: the absolute path of the binary,
//! the arguments of `watch` (checked by the type `watch` itself parses them
//! with) and the environment. One table in this module says what becomes of
//! each variable:
//!
//! | variable | in the unit |
//! |---|---|
//! | `NOTELET_REMOTE_URL`, `NOTELET_FILE_ROOT` | written; `install` refuses without them |
//! | `NOTELET_REMOTE_TOKEN_FILE`, `XDG_STATE_HOME`, `RUST_LOG` | written when the shell of `install` has them, else unset |
//! | `DATABASE_URL`, `NOTELET_DATABASE_URL`, `NOTELET_REMOTE_TOKEN`, `NOTELET_SPACE` | never written, always unset |
//!
//! "Unset" is `UnsetEnvironment=`: what the environment of the service manager
//! holds does not reach the service, so it does not stop the start, present
//! another token or keep its record elsewhere than `status` looks.
//!
//! **No secret is written to a unit.** `install` refuses a token given only as
//! `NOTELET_REMOTE_TOKEN` and a remote URL with user information, and asks for
//! `NOTELET_REMOTE_TOKEN_FILE`; no error shows a value.
//!
//! `install` also refuses what it knows would not work: `--once` or
//! `--dry-run` (the service would end after one round), `--include` or `--ext`
//! that `watch` would refuse, a path of the binary with `$` (systemd takes no
//! variable in the program it runs, nor an escape for one), a remote URL that
//! is not `http(s)` or has no host, a relative file root or token file (the
//! service has another working directory), and a value that is not UTF-8 or
//! has a control character (a unit cannot carry it).
//!
//! # Status
//!
//! What a unit is compared with comes from the unit, not from the shell that
//! asks: the unit is read back ([`read_back`]), only the binary is replaced by
//! the running one, and the result of [`render`] is compared with the file. It
//! **matches**, the **binary differs**, or it was **edited by hand** (anything
//! [`render`] would not write). A release that changes what [`render`] writes
//! makes older units show as edited by hand; `service install` again writes
//! them anew. The record of `watch` is found from the environment read back;
//! `HOME`, which a unit does not set, is the one of the shell, and so is the
//! place of the units. A record that is not there means that no round has run
//! yet; one that cannot be read is an error.
//!
//! The "last round" is the last one that was **recorded**, not the last that
//! ran: a round that changes nothing is recorded once in ten minutes, and one
//! that cannot reach the remote is not recorded. The journal has the rest.
//!
//! Of that round, the files that failed are told by path with the reason that
//! was logged (as many as the record lists, then the number of the others; a
//! record written by 0.12.0 has only the number), and the stopped files by
//! path with why they are stopped.
//!
//! An error of one service or of one item does not hide the others: all are
//! told first, and then the command fails with the errors.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Parser, Subcommand};

use crate::watch::include::Select;
use crate::watch::state::{state_dir, Entry, Record, RecordFile, Why};
use crate::watch::WatchArgs;

const UNIT_PREFIX: &str = "notelet-watch-";
const UNIT_SUFFIX: &str = ".service";
/// The flag of every `systemctl` call.
const USER_FLAG: &str = "--user";

const REMOTE_URL: &str = "NOTELET_REMOTE_URL";
const TOKEN_VALUE: &str = "NOTELET_REMOTE_TOKEN";
const TOKEN_FILE: &str = "NOTELET_REMOTE_TOKEN_FILE";
const FILE_ROOT: &str = "NOTELET_FILE_ROOT";
const STATE_HOME: &str = "XDG_STATE_HOME";
const LOG: &str = "RUST_LOG";
const DATABASE_URL: &str = "DATABASE_URL";
const NOTELET_DATABASE_URL: &str = "NOTELET_DATABASE_URL";
const SPACE: &str = "NOTELET_SPACE";

/// What a unit does with a variable of the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Policy {
    /// Written; `install` refuses without it.
    Required,
    /// Written when the shell of `install` has it, else unset.
    IfSet,
    /// Never written, always unset.
    Never,
}

/// The one table of the environment of a unit: what `install` reads from its
/// shell, what [`render`] writes and unsets, and what [`read_back`] takes back.
const VARIABLES: [(&str, Policy); 9] = [
    (REMOTE_URL, Policy::Required),
    (TOKEN_FILE, Policy::IfSet),
    (FILE_ROOT, Policy::Required),
    (STATE_HOME, Policy::IfSet),
    (LOG, Policy::IfSet),
    (DATABASE_URL, Policy::Never),
    (NOTELET_DATABASE_URL, Policy::Never),
    (TOKEN_VALUE, Policy::Never),
    (SPACE, Policy::Never),
];

/// The commands of `notelet-mcp service`.
#[derive(Subcommand)]
pub enum ServiceCmd {
    /// Write the unit of a `watch`, enable it and (re)start it.
    Install {
        /// A label for the service: `[a-z0-9-]{1,32}`.
        #[arg(long, value_parser = ServiceName::parse)]
        name: ServiceName,
        /// Print the unit and the commands, and do nothing.
        #[arg(long)]
        print: bool,
        /// The arguments of `watch`, after `--`.
        #[arg(last = true, required = true)]
        watch: Vec<String>,
    },
    /// Say whether the services run, whether their units are current, and what
    /// the last round did.
    Status {
        /// One service; all of them without it.
        #[arg(long, value_parser = ServiceName::parse)]
        name: Option<ServiceName>,
    },
    /// Stop a service and remove its unit; notes and the record stay.
    Uninstall {
        #[arg(long, value_parser = ServiceName::parse)]
        name: ServiceName,
        /// Print the commands, and do nothing.
        #[arg(long)]
        print: bool,
    },
}

/// The label of one service.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ServiceName(String);

impl ServiceName {
    fn parse(raw: &str) -> Result<Self, String> {
        let allowed = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-';
        if (1..=32).contains(&raw.len()) && raw.bytes().all(allowed) {
            Ok(Self(raw.to_string()))
        } else {
            Err("a name matches [a-z0-9-]{1,32}".to_string())
        }
    }

    /// The file name of the unit.
    fn unit(&self) -> String {
        format!("{UNIT_PREFIX}{}{UNIT_SUFFIX}", self.0)
    }

    /// The name of a unit file, when it is one of these.
    fn from_unit(file: &str) -> Option<Self> {
        let name = file.strip_prefix(UNIT_PREFIX)?.strip_suffix(UNIT_SUFFIX)?;
        Self::parse(name).ok()
    }
}

/// The values of the shell a command runs in. It holds the token, so it has no
/// `Debug`.
#[derive(Clone, Default)]
struct ShellEnv {
    /// Those of [`VARIABLES`] that are set.
    variables: BTreeMap<&'static str, OsString>,
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
}

impl ShellEnv {
    fn from_process() -> Self {
        Self {
            variables: VARIABLES
                .into_iter()
                .filter_map(|(name, _)| Some((name, std::env::var_os(name)?)))
                .collect(),
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME"),
            home: std::env::var_os("HOME"),
        }
    }
}

/// Why a unit is not made. No variant carries a value of the environment.
#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("{0} is not set")]
    Missing(&'static str),
    #[error("{0} is not UTF-8")]
    NotText(&'static str),
    #[error("{0} holds a control character, which a unit file cannot carry")]
    ControlCharacter(&'static str),
    #[error("{0} must be an absolute path: the service has another working directory")]
    Relative(&'static str),
    #[error("NOTELET_REMOTE_URL must start with http:// or https://")]
    Scheme,
    #[error("NOTELET_REMOTE_URL has no host")]
    NoHost,
    #[error(
        "the path of the binary holds `$`, which systemd does not take in the program it runs: \
         install the binary under another path"
    )]
    DollarInBinary,
    #[error(
        "`--once` and `--dry-run` end after one round, and a service keeps running: leave them out"
    )]
    OneRound,
    #[error(
        "NOTELET_REMOTE_URL holds user information, and a secret is not written to a unit: \
         take it out of the URL and give the token with NOTELET_REMOTE_TOKEN_FILE"
    )]
    UserInfo,
    #[error(
        "the token is only in NOTELET_REMOTE_TOKEN, and a secret is not written to a unit: \
         put it in a file and set NOTELET_REMOTE_TOKEN_FILE to that file"
    )]
    TokenValueOnly,
    #[error("the arguments of watch: {0}")]
    Watch(String),
}

/// The arguments of `watch` as its own type parses them.
#[derive(Parser)]
#[command(name = "watch", no_binary_name = true)]
struct WatchWords {
    #[command(flatten)]
    args: WatchArgs,
}

/// Everything that goes into a unit.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnitSpec {
    binary: String,
    watch: Vec<String>,
    /// The variables the unit writes; none of [`Policy::Never`].
    environment: BTreeMap<&'static str, String>,
}

impl UnitSpec {
    /// The one place that decides what a unit may hold. An empty variable is
    /// an unset one.
    fn new(binary: &OsStr, watch: &[String], env: &ShellEnv) -> Result<Self, Refusal> {
        let binary =
            text("the path of the binary", Some(binary))?.ok_or(Refusal::Missing("the binary"))?;
        if !Path::new(&binary).is_absolute() {
            return Err(Refusal::Relative("the path of the binary"));
        }
        if binary.contains('$') {
            return Err(Refusal::DollarInBinary);
        }
        for word in watch {
            no_control("an argument of watch", word)?;
        }
        let args = WatchWords::try_parse_from(watch)
            .map_err(|e| Refusal::Watch(e.to_string()))?
            .args;
        if args.once || args.dry_run {
            return Err(Refusal::OneRound);
        }
        Select::parse(&args.include, &args.ext).map_err(|e| Refusal::Watch(format!("{e:#}")))?;

        let mut environment = BTreeMap::new();
        for (name, policy) in VARIABLES {
            if policy == Policy::Never {
                continue;
            }
            match text(name, env.variables.get(name).map(OsString::as_os_str))? {
                Some(value) => {
                    environment.insert(name, value);
                }
                None if policy == Policy::Required => return Err(Refusal::Missing(name)),
                None => {}
            }
        }

        check_url(
            environment
                .get(REMOTE_URL)
                .ok_or(Refusal::Missing(REMOTE_URL))?,
        )?;
        match environment.get(TOKEN_FILE) {
            Some(file) if !Path::new(file).is_absolute() => {
                return Err(Refusal::Relative(TOKEN_FILE));
            }
            None if env
                .variables
                .get(TOKEN_VALUE)
                .is_some_and(|t| !t.is_empty()) =>
            {
                return Err(Refusal::TokenValueOnly);
            }
            _ => {}
        }
        let file_root = environment
            .get(FILE_ROOT)
            .ok_or(Refusal::Missing(FILE_ROOT))?;
        if !Path::new(file_root).is_absolute() {
            return Err(Refusal::Relative(FILE_ROOT));
        }

        Ok(Self {
            binary,
            watch: watch.to_vec(),
            environment,
        })
    }

    /// The value the unit writes for `name`.
    fn value(&self, name: &str) -> Option<&str> {
        self.environment.get(name).map(String::as_str)
    }

    /// The variables the unit writes, in the order of [`VARIABLES`].
    fn written(&self) -> impl Iterator<Item = (&'static str, &str)> {
        VARIABLES
            .into_iter()
            .filter_map(move |(name, _)| Some((name, self.value(name)?)))
    }

    /// The variables unset for the service: every other one of [`VARIABLES`].
    fn unset(&self) -> impl Iterator<Item = &'static str> + '_ {
        VARIABLES
            .into_iter()
            .map(|(name, _)| name)
            .filter(move |name| self.value(name).is_none())
    }
}

/// Refuse a remote URL that is not `http(s)`, holds user information or has no
/// host. `\` ends the authority as `/` does, because the URL parser of the
/// client reads it as one: `http:///user@host` and its like would otherwise
/// put user information past this check.
fn check_url(url: &str) -> Result<(), Refusal> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or(Refusal::Scheme)?;
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(Refusal::UserInfo);
    }
    if authority.is_empty() || authority.starts_with(':') {
        return Err(Refusal::NoHost);
    }
    Ok(())
}

/// A variable as the text of a unit; `None` when unset or empty.
fn text(name: &'static str, value: Option<&OsStr>) -> Result<Option<String>, Refusal> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let value = value.to_str().ok_or(Refusal::NotText(name))?;
    no_control(name, value)?;
    Ok(Some(value.to_string()))
}

fn no_control(name: &'static str, value: &str) -> Result<(), Refusal> {
    if value.chars().any(char::is_control) {
        return Err(Refusal::ControlCharacter(name));
    }
    Ok(())
}

/// The unit file of `spec`: the one way a unit is made.
fn render(spec: &UnitSpec) -> String {
    let mut unit = String::from(
        "# Written by `notelet-mcp service install`.\n\
         [Unit]\n\
         Description=notelet watch\n\
         \n\
         [Service]\n",
    );
    for (name, value) in spec.written() {
        unit.push_str("Environment=");
        unit.push_str(&quoted(&format!("{name}={value}"), false));
        unit.push('\n');
    }
    unit.push_str("UnsetEnvironment=");
    unit.push_str(&spec.unset().collect::<Vec<_>>().join(" "));
    unit.push('\n');
    let words: Vec<String> = [spec.binary.as_str(), "watch"]
        .into_iter()
        .chain(spec.watch.iter().map(String::as_str))
        .map(|word| quoted(word, true))
        .collect();
    unit.push_str("ExecStart=");
    unit.push_str(&words.join(" "));
    unit.push_str(
        "\n\
         Restart=on-failure\n\
         RestartSec=30\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
    );
    unit
}

/// One word in double quotes. `%` starts a specifier everywhere; `$` starts a
/// variable only in a command line.
fn quoted(word: &str, command_line: bool) -> String {
    let mut out = String::from("\"");
    for c in word.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' if command_line => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The words of a line that [`quoted`] wrote, separated by one space.
fn unquoted(line: &str, command_line: bool) -> Option<Vec<String>> {
    let mut chars = line.chars();
    let mut words = Vec::new();
    loop {
        if chars.next()? != '"' {
            return None;
        }
        let mut word = String::new();
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => match chars.next()? {
                    c @ ('\\' | '"') => word.push(c),
                    _ => return None,
                },
                '%' => word.push(chars.next().filter(|c| *c == '%')?),
                '$' if command_line => word.push(chars.next().filter(|c| *c == '$')?),
                c => word.push(c),
            }
        }
        words.push(word);
        match chars.next() {
            None => return Some(words),
            Some(' ') => {}
            Some(_) => return None,
        }
    }
}

/// The spec of a unit that [`render`] writes; `None` for any other text.
fn read_back(unit: &str) -> Option<UnitSpec> {
    let mut env = ShellEnv::default();
    let mut command = None;
    for line in unit.lines() {
        if let Some(rest) = line.strip_prefix("Environment=") {
            let assignment = unquoted(rest, false)?.pop()?;
            let (name, value) = assignment.split_once('=')?;
            let (name, _) = VARIABLES
                .into_iter()
                .find(|(known, policy)| *known == name && *policy != Policy::Never)?;
            env.variables.insert(name, value.into());
        } else if let Some(rest) = line.strip_prefix("ExecStart=") {
            command = Some(unquoted(rest, true)?);
        }
    }
    let command = command?;
    let [binary, watch, args @ ..] = command.as_slice() else {
        return None;
    };
    if watch != "watch" {
        return None;
    }
    let spec = UnitSpec::new(OsStr::new(binary), args, &env).ok()?;
    (render(&spec) == unit).then_some(spec)
}

/// Whether a unit file is what would be written now, with the spec read back
/// from it when there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UnitState {
    Matches(UnitSpec),
    OtherBinary(UnitSpec),
    EditedByHand,
}

impl UnitState {
    fn spec(&self) -> Option<&UnitSpec> {
        match self {
            Self::Matches(spec) | Self::OtherBinary(spec) => Some(spec),
            Self::EditedByHand => None,
        }
    }
}

impl std::fmt::Display for UnitState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Matches(_) => "matches",
            Self::OtherBinary(_) => "the binary differs (install again to use this one)",
            Self::EditedByHand => "edited by hand",
        })
    }
}

/// Compare the unit file with the unit of its own spec under `binary`.
fn compare(unit: &[u8], binary: &OsStr) -> UnitState {
    let read = std::str::from_utf8(unit)
        .ok()
        .and_then(|unit| Some((unit, read_back(unit)?)));
    let Some((unit, spec)) = read else {
        return UnitState::EditedByHand;
    };
    let current = binary.to_str().is_some_and(|binary| {
        render(&UnitSpec {
            binary: binary.to_string(),
            ..spec.clone()
        }) == unit
    });
    if current {
        UnitState::Matches(spec)
    } else {
        UnitState::OtherBinary(spec)
    }
}

/// One thing `install` or `uninstall` does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Write { path: PathBuf, unit: String },
    Remove { path: PathBuf },
    Systemctl(Vec<String>),
}

fn systemctl_step<const N: usize>(args: [&str; N]) -> Step {
    Step::Systemctl(args.iter().map(|a| a.to_string()).collect())
}

/// What `install` does, in order. It can be run again at any time.
fn install_steps(name: &ServiceName, path: PathBuf, unit: String) -> Vec<Step> {
    let service = name.unit();
    vec![
        Step::Write { path, unit },
        systemctl_step(["daemon-reload"]),
        systemctl_step(["enable", &service]),
        systemctl_step(["restart", &service]),
    ]
}

/// What `uninstall` does, in order: nothing when there is no unit. The unit is
/// removed only after the service is stopped.
fn uninstall_steps(name: &ServiceName, path: PathBuf, installed: bool) -> Vec<Step> {
    if !installed {
        return Vec::new();
    }
    vec![
        systemctl_step(["disable", "--now", &name.unit()]),
        Step::Remove { path },
        systemctl_step(["daemon-reload"]),
    ]
}

/// What a `systemctl` call answered.
struct Ran {
    success: bool,
    status: String,
    stdout: String,
    stderr: String,
}

/// `systemctl --user`, behind a trait so that a test calls nothing real.
trait Systemctl {
    fn run(&self, args: &[String]) -> io::Result<Ran>;
}

struct UserSystemctl;

impl Systemctl for UserSystemctl {
    fn run(&self, args: &[String]) -> io::Result<Ran> {
        let out = std::process::Command::new("systemctl")
            .arg(USER_FLAG)
            .args(args)
            .output()?;
        Ok(Ran {
            success: out.status.success(),
            status: out.status.to_string(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

fn command_line(args: &[String]) -> String {
    format!("systemctl {USER_FLAG} {}", args.join(" "))
}

/// Run one call; a failure is an error with the command and what it printed.
fn call(systemctl: &dyn Systemctl, args: &[String]) -> anyhow::Result<String> {
    let shown = command_line(args);
    let ran = systemctl
        .run(args)
        .with_context(|| format!("cannot run `{shown}`"))?;
    anyhow::ensure!(
        ran.success,
        "`{shown}` failed ({}):\n{}{}",
        ran.status,
        ran.stdout,
        ran.stderr
    );
    Ok(ran.stdout)
}

/// Do the steps, stopping at the first that fails.
fn execute(steps: &[Step], systemctl: &dyn Systemctl) -> anyhow::Result<()> {
    for step in steps {
        match step {
            Step::Write { path, unit } => {
                write_unit(path, unit)
                    .with_context(|| format!("cannot write {}", path.display()))?;
            }
            Step::Remove { path } => std::fs::remove_file(path)
                .with_context(|| format!("cannot remove {}", path.display()))?,
            Step::Systemctl(args) => {
                call(systemctl, args)?;
            }
        }
    }
    Ok(())
}

fn write_unit(path: &Path, unit: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::files::write_atomic(path, unit.as_bytes())?;
    crate::local_cache::private_file(path)
}

/// `--print`: the same steps, said instead of done.
fn print_steps(steps: &[Step], out: &mut dyn Write) -> io::Result<()> {
    for step in steps {
        match step {
            Step::Write { path, unit } => writeln!(out, "write {}:\n{unit}", path.display())?,
            Step::Remove { path } => writeln!(out, "remove {}", path.display())?,
            Step::Systemctl(args) => writeln!(out, "run {}", command_line(args))?,
        }
    }
    Ok(())
}

/// Where the units of the user are.
fn unit_dir(env: &ShellEnv) -> anyhow::Result<PathBuf> {
    let absolute = |v: &&OsString| Path::new(v).is_absolute();
    let base = match env.xdg_config_home.as_ref().filter(absolute) {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(
            env.home
                .as_ref()
                .filter(absolute)
                .context("set XDG_CONFIG_HOME or HOME to an absolute path")?,
        )
        .join(".config"),
    };
    Ok(base.join("systemd").join("user"))
}

/// `notelet-mcp service ...`. It reads no configuration of a store: `status`
/// and `uninstall` need none, and `install` takes what [`UnitSpec::new`] does.
pub async fn command(cmd: ServiceCmd) -> anyhow::Result<()> {
    anyhow::ensure!(
        cfg!(target_os = "linux"),
        "`service` is not supported on this system (it needs systemd on Linux): run \
         `notelet-mcp watch` in the foreground"
    );
    tokio::task::spawn_blocking(move || {
        let binary = std::env::current_exe().context("cannot tell where this binary is")?;
        run(
            cmd,
            &ShellEnv::from_process(),
            binary.as_os_str(),
            &UserSystemctl,
            &mut io::stdout(),
        )
    })
    .await?
}

fn run(
    cmd: ServiceCmd,
    env: &ShellEnv,
    binary: &OsStr,
    systemctl: &dyn Systemctl,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    match cmd {
        ServiceCmd::Install { name, print, watch } => {
            let spec = UnitSpec::new(binary, &watch, env)?;
            let path = unit_dir(env)?.join(name.unit());
            let steps = install_steps(&name, path, render(&spec));
            if print {
                print_steps(&steps, out)?;
            } else {
                execute(&steps, systemctl)?;
                writeln!(out, "installed and started {}", name.unit())?;
            }
        }
        ServiceCmd::Status { name } => {
            let dir = unit_dir(env)?;
            let names = match name {
                Some(name) => vec![name],
                None => installed(&dir)?,
            };
            if names.is_empty() {
                writeln!(out, "no watch service is installed")?;
            }
            let mut failures = Vec::new();
            for name in names {
                status(&name, &dir, env, binary, systemctl, out, &mut failures)?;
            }
            anyhow::ensure!(
                failures.is_empty(),
                "the status could not be told in full:\n{}",
                failures.join("\n")
            );
        }
        ServiceCmd::Uninstall { name, print } => {
            let path = unit_dir(env)?.join(name.unit());
            let exists = path
                .try_exists()
                .with_context(|| format!("cannot look at {}", path.display()))?;
            let steps = uninstall_steps(&name, path, exists);
            if steps.is_empty() {
                writeln!(out, "{} is not installed; nothing to do", name.unit())?;
            } else if print {
                print_steps(&steps, out)?;
            } else {
                execute(&steps, systemctl)?;
                writeln!(
                    out,
                    "removed {} (its notes and record are kept)",
                    name.unit()
                )?;
            }
        }
    }
    Ok(())
}

/// The services that have a unit in `dir`, by name.
fn installed(dir: &Path) -> anyhow::Result<Vec<ServiceName>> {
    let context = || format!("cannot read {}", dir.display());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(context),
    };
    let mut names = Vec::new();
    for entry in entries {
        let file = entry.with_context(context)?.file_name();
        names.extend(file.to_str().and_then(ServiceName::from_unit));
    }
    names.sort();
    Ok(names)
}

/// The status of one service. An item that cannot be told is marked in `out`
/// and its error is added to `failures`; the other items are told all the same.
fn status(
    name: &ServiceName,
    dir: &Path,
    env: &ShellEnv,
    binary: &OsStr,
    systemctl: &dyn Systemctl,
    out: &mut dyn Write,
    failures: &mut Vec<String>,
) -> io::Result<()> {
    let service = name.unit();
    let path = dir.join(&service);
    writeln!(out, "{service}")?;
    let unit = match std::fs::read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return writeln!(out, "  not installed");
        }
        read => read.with_context(|| format!("cannot read {}", path.display())),
    };

    match manager_state(&service, systemctl) {
        Ok(said) => out.write_all(said.as_bytes())?,
        Err(e) => unknown(out, failures, &service, "state", e)?,
    }

    let state = match unit {
        Ok(unit) => {
            let state = compare(&unit, binary);
            writeln!(out, "  unit: {state}")?;
            Some(state)
        }
        Err(e) => {
            unknown(out, failures, &service, "unit", e)?;
            None
        }
    };
    let Some(spec) = state.as_ref().and_then(UnitState::spec) else {
        return writeln!(
            out,
            "  last round: unknown (the record cannot be found from this unit)"
        );
    };
    match record_of(spec, env.home.as_deref()) {
        Ok((file, record)) => last_round(&service, &file, &record, out),
        Err(e) => unknown(out, failures, &service, "last round", e),
    }
}

/// Mark `item` of `service` as unknown in the status and keep its error.
fn unknown(
    out: &mut dyn Write,
    failures: &mut Vec<String>,
    service: &str,
    item: &str,
    e: anyhow::Error,
) -> io::Result<()> {
    failures.push(format!("{service}: {item}: {e:#}"));
    writeln!(out, "  {item}: unknown (see the error below)")
}

/// What the service manager says of `service`, as lines of the status.
fn manager_state(service: &str, systemctl: &dyn Systemctl) -> anyhow::Result<String> {
    let show = ["show", service, "--property=LoadState,ActiveState,SubState"].map(String::from);
    let shown = call(systemctl, &show)?;
    let property = |key: &str| {
        shown
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .with_context(|| format!("`{}` gave no {key}", command_line(&show)))
    };
    let mut said = format!(
        "  state: {} ({})\n",
        property("ActiveState")?,
        property("SubState")?
    );
    if property("LoadState")? != "loaded" {
        said.push_str("  the manager does not know this unit: run `service install` again\n");
    }
    Ok(said)
}

/// The record of the unit's `watch`, and the file it is in.
fn record_of(spec: &UnitSpec, home: Option<&OsStr>) -> anyhow::Result<(PathBuf, Record)> {
    let value = |name: &'static str| {
        spec.value(name)
            .with_context(|| format!("the unit has no {name}"))
    };
    // `watch` keys its record by the canonical root
    let root = std::fs::canonicalize(value(FILE_ROOT)?).map_err(|e| {
        anyhow::anyhow!(
            "cannot find the record: the unit's NOTELET_FILE_ROOT cannot be opened: {}",
            e.kind()
        )
    })?;
    let dir = state_dir(
        value(REMOTE_URL)?,
        &root,
        spec.value(STATE_HOME).map(OsStr::new),
        home,
    )
    .context("cannot find the record: set HOME to an absolute path")?;
    let file = RecordFile::unlocked(&dir);
    let record = file.load()?;
    Ok((file.path().to_path_buf(), record))
}

/// What the record says of the last round that was recorded. Its time is
/// printed as RFC 3339 in UTC ending in `Z`.
fn last_round(service: &str, file: &Path, record: &Record, out: &mut dyn Write) -> io::Result<()> {
    match &record.last {
        None => writeln!(out, "  last round: none yet")?,
        Some(last) => writeln!(
            out,
            "  last round: {} (created {}, replaced {}, adopted {}, failed {})",
            last.at,
            last.tally.created,
            last.tally.replaced,
            last.tally.adopted,
            last.tally.failures.total()
        )?,
    }
    writeln!(
        out,
        "  (the last round recorded, not the last run: an unchanged one is recorded once in ten \
         minutes, one that cannot reach the remote is not; see `journalctl --user -u {service}`)"
    )?;
    let Some(last) = &record.last else {
        return Ok(());
    };
    let tally = &last.tally;
    for (why, n) in &tally.skipped {
        writeln!(out, "  skipped, {why}: {n}")?;
    }
    if tally.space_changed {
        writeln!(
            out,
            "  stopped: the remote is in another space than the record, so nothing is sent \
             (to send to that space, remove {})",
            file.display()
        )?;
    }
    for failure in tally.failures.listed() {
        writeln!(out, "  failed: {} ({})", failure.path, failure.reason)?;
    }
    if tally.failures.unlisted() > 0 {
        writeln!(out, "  failed, not listed: {}", tally.failures.unlisted())?;
    }
    for (path, entry) in record.sent.iter().flat_map(|sent| &sent.paths) {
        if let Entry::Stopped { why, .. } = entry {
            match why {
                Why::Conflict(conflict) => {
                    writeln!(out, "  conflict: {} ({conflict})", path.as_str())?;
                }
                Why::Held { kind } => writeln!(out, "  held: {} ({kind})", path.as_str())?,
            }
        }
    }
    Ok(())
}
