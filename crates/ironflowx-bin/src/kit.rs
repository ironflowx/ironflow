//! The executor test kit: `ironflowx kit -- <subject command…>` checks, by machine, that an
//! executor follows the protocol (docs/executors.md, "The executor test kit").
//!
//! Each scenario gets a fresh engine, opened in process on a clock the kit can jump forward and
//! served through the door on loopback, and drives the subject through the kit subject contract
//! (A1).

mod clock;
mod log;
mod scenarios;
mod subject;
mod world;

use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write as _};
use std::pin::pin;
use std::str::FromStr;
use std::sync::Arc;

use ironflowx_core::ErrorKind;
use ironflowx_proto::OpError;
use tokio::signal::unix::{SignalKind, signal};

use scenarios::Scenario;
use world::{Halt, World};

/// The rules a failure's anchor is in: foundation's `docs/protocol.md`, at the tag of the
/// foundation release `Cargo.lock` holds. A test holds the three together: this, the lock, and
/// the links in `docs/executors.md`.
const PROTOCOL: &str = "https://github.com/ironflowx/foundation/blob/v0.7.0/docs/protocol.md";

/// A foundation release, whose protocol a subject targets: `0.4`, the first with the step
/// protocol, or a later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Release {
    major: u32,
    minor: u32,
}

impl Release {
    const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }
}

impl FromStr for Release {
    type Err = String;

    /// `<major>.<minor>`, or the same with a patch number, which changes no protocol.
    fn from_str(text: &str) -> Result<Self, String> {
        let number = |part: &str| {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| part.parse::<u32>().ok()).flatten()
        };
        let mut parts = text.split('.');
        let release = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(major), Some(minor), patch, None)
                if patch.is_none_or(|p| number(p).is_some()) =>
            {
                number(major).zip(number(minor))
            }
            _ => None,
        };
        match release {
            Some((major, minor)) if Self::new(major, minor) >= Self::new(0, 4) => {
                Ok(Self::new(major, minor))
            }
            Some(_) => Err("the step protocol began in release 0.4".into()),
            None => Err("a release is <major>.<minor>, as 0.6".into()),
        }
    }
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// How a scenario went, as its line says it.
enum Outcome {
    Pass(String),
    Fail(String),
    Skipped(String),
}

impl Outcome {
    const fn result(&self) -> &'static str {
        match self {
            Self::Pass(_) => "pass",
            Self::Fail(_) => "fail",
            Self::Skipped(_) => "skipped",
        }
    }
}

/// Runs every scenario of `protocol` and the releases before it, or every scenario without one,
/// against the subject that `command` starts. Writes one JSON line per scenario to stdout and a
/// summary to stderr. Whether every scenario that ran passed.
///
/// # Errors
///
/// When the kit itself could not go on: the subject's command cannot be started (`Invalid`), or
/// the kit's engine or its output failed.
pub fn run(protocol: Option<Release>, command: Vec<OsString>) -> Result<bool, OpError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| internal(format!("cannot start the kit's runtime: {e}")))?;
    let result = runtime.block_on(async {
        let mut signals = pin!(stop_signal());
        // A signal drops the scenario in hand, and with it its subjects, which the kit then
        // kills: each leads a process group of its own, so the signal did not reach it.
        tokio::select! {
            biased;
            signalled = &mut signals => Err(signalled),
            result = run_scenarios(protocol, command.into()) => result,
        }
    });
    // A dropped call can still have a blocking read.
    runtime.shutdown_background();
    result
}

/// Resolves at SIGINT or SIGTERM, with the refusal the kit then ends with.
async fn stop_signal() -> OpError {
    let watch = |kind| signal(kind).map_err(|e| internal(format!("cannot watch for signals: {e}")));
    let (mut interrupt, mut terminate) = match (
        watch(SignalKind::interrupt()),
        watch(SignalKind::terminate()),
    ) {
        (Ok(interrupt), Ok(terminate)) => (interrupt, terminate),
        (Err(error), _) | (_, Err(error)) => return error,
    };
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    let message = "a signal stopped the kit before every scenario ran".into();
    kit_error(ErrorKind::Unavailable, message)
}

async fn run_scenarios(
    protocol: Option<Release>,
    command: Arc<[OsString]>,
) -> Result<bool, OpError> {
    let (mut ran, mut passed) = (0, 0);
    for scenario in Scenario::ALL {
        let outcome = match protocol {
            Some(target) if scenario.protocol > target => Outcome::Skipped(format!(
                "skipped: it tests the protocol of {}, after --protocol {target}",
                scenario.protocol
            )),
            _ => play(scenario, command.clone()).await?,
        };
        if !matches!(outcome, Outcome::Skipped(_)) {
            ran += 1;
        }
        if matches!(outcome, Outcome::Pass(_)) {
            passed += 1;
        }
        report(scenario, &outcome)?;
    }
    let summary = format!("kit: {passed} of {ran} scenarios passed; the rules are in {PROTOCOL}");
    writeln!(io::stderr(), "{summary}").map_err(|e| unprinted(&e))?;
    Ok(passed == ran)
}

/// One scenario in a world of its own.
async fn play(scenario: &Scenario, command: Arc<[OsString]>) -> Result<Outcome, OpError> {
    let mut world = World::open(command).await?;
    let played = scenario.play(&mut world).await;
    for note in world.close().await {
        let line = format!("kit: {}: {note}", scenario.name);
        writeln!(io::stderr(), "{line}").map_err(|e| unprinted(&e))?;
    }
    match played {
        Ok(observed) => Ok(Outcome::Pass(observed)),
        Err(Halt::Failed(observed)) => Ok(Outcome::Fail(observed)),
        Err(Halt::Kit(error)) => Err(error),
    }
}

/// The scenario's line on stdout, its fields in this order, and its line of the summary. The
/// line is one line on a terminal too, where D65 indents an answer (A1).
fn report(scenario: &Scenario, outcome: &Outcome) -> Result<(), OpError> {
    let rule = scenario.rule;
    let (Outcome::Pass(observed) | Outcome::Fail(observed) | Outcome::Skipped(observed)) = outcome;
    let text = |text: &str| serde_json::Value::from(text).to_string();
    let line = format!(
        "{{\"scenario\":{},\"result\":{},\"expected\":{},\"observed\":{},\"rule\":{}}}",
        text(scenario.name),
        text(outcome.result()),
        text(scenario.expected),
        text(observed),
        text(rule),
    );
    writeln!(io::stdout(), "{line}").map_err(|e| unprinted(&e))?;
    let name = scenario.name;
    let line = match outcome {
        Outcome::Fail(_) => format!("kit: {name}: FAIL {rule}: {observed}"),
        _ => format!("kit: {name}: {}", outcome.result()),
    };
    writeln!(io::stderr(), "{line}").map_err(|e| unprinted(&e))
}

/// A failure of the kit itself, as against a scenario's: it ends the run with this envelope.
fn kit_error(kind: ErrorKind, message: String) -> OpError {
    OpError {
        reason: None,
        kind,
        message,
        hint: None,
    }
}

fn internal(message: String) -> OpError {
    kit_error(ErrorKind::Internal, message)
}

fn unprinted(error: &io::Error) -> OpError {
    internal(format!("cannot write the kit's output: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_is_a_major_and_a_minor_from_0_4_on() {
        assert_eq!("0.4".parse(), Ok(Release::new(0, 4)));
        assert_eq!("0.6.0".parse(), Ok(Release::new(0, 6)));
        assert_eq!("1.0".parse(), Ok(Release::new(1, 0)));
        assert!("0.10".parse::<Release>().unwrap() > "0.9".parse().unwrap());
        for malformed in [
            "", "0", "0.", ".6", "0.x", "0.6.", "0.6.0.1", "+0.6", "0.6-rc1",
        ] {
            let error = malformed.parse::<Release>().unwrap_err();
            assert_eq!(error, "a release is <major>.<minor>, as 0.6", "{malformed}");
        }
        let early = "0.3".parse::<Release>().unwrap_err();
        assert_eq!(early, "the step protocol began in release 0.4");
    }

    /// The foundation release the workspace requires: `ironflowx-proto`'s version in the root
    /// manifest, or, while an app pair names a commit there, the version that commit's crates
    /// carry in `Cargo.lock`. Not the lock alone: foundation's `conformance` job runs this suite
    /// against its checkout and moves the lock to the checkout's version, a release's bump
    /// among them, while these docs still describe the release required here.
    fn required_foundation() -> String {
        let manifest = include_str!("../../../Cargo.toml");
        let line = manifest
            .lines()
            .find(|line| line.starts_with("ironflowx-proto = "))
            .expect("ironflowx-proto in [workspace.dependencies]");
        let requirement = &line["ironflowx-proto = ".len()..];
        if let Some(version) = requirement
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
        {
            return version.to_owned();
        }
        assert!(requirement.contains("git = "), "{line}");
        let lock = include_str!("../../../Cargo.lock");
        let (_, rest) = lock
            .split_once("name = \"ironflowx-proto\"\nversion = \"")
            .expect("ironflowx-proto in Cargo.lock");
        rest.split_once('"').expect("a quoted version").0.to_owned()
    }

    /// A new foundation release, or a scenario that changes, fails here until the page and the
    /// links follow. The links name a release's tag, never a commit: an app pair pins a commit
    /// whose crates still carry the last release's version, so the links stay at that tag.
    #[test]
    fn the_docs_link_each_scenarios_rule_at_the_tag_of_the_foundation_the_workspace_pins() {
        let tag = PROTOCOL
            .strip_prefix("https://github.com/ironflowx/foundation/blob/")
            .and_then(|rest| rest.strip_suffix("/docs/protocol.md"))
            .expect("the page at a tag");
        let version = tag.strip_prefix('v').expect("a release's tag");
        assert_eq!(version, required_foundation(), "{tag}");
        let docs = include_str!("../../../docs/executors.md");
        let links = docs.matches("/docs/protocol.md").count();
        assert_eq!(
            docs.matches(PROTOCOL).count(),
            links,
            "a link at another commit"
        );
        for scenario in Scenario::ALL {
            let Scenario {
                name,
                protocol,
                rule,
                ..
            } = scenario;
            let begins = format!("| `{name}` | {protocol} | ");
            let row = docs.lines().find(|line| line.starts_with(&begins));
            let row = row.unwrap_or_else(|| panic!("no row begins {begins}"));
            let ends = format!("| [`{rule}`]({PROTOCOL}{rule}) |");
            assert!(row.ends_with(&ends), "{row}");
        }
        // Every other page of foundation's that the guide links is at that tag too.
        let pages = "https://github.com/ironflowx/foundation/blob/";
        assert_eq!(
            docs.matches(&format!("{pages}{tag}/")).count(),
            docs.matches(pages).count(),
            "a page at another tag, or at a commit"
        );
    }

    /// The guide's last word is the kit: a client is not done until every scenario passes.
    #[test]
    fn the_guide_ends_with_the_kit_instruction() {
        let docs = include_str!("../../../docs/executors.md");
        let (_, last) = docs.rsplit_once("\n## ").expect("a last section");
        assert!(last.starts_with("Before you call it done\n"), "{last}");
        assert!(last.contains("ironflowx kit -- <your executor>"), "{last}");
        assert!(last.contains("until every scenario passes"), "{last}");
    }
}
