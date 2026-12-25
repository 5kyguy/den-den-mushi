//! `r2-d2-exec-argv`: a notification may name a program to run when the
//! user clicks its card.
//!
//! Any session peer can send that hint, so it only runs a program that
//! `exec_allowlist` in `config.toml` names by absolute path. The list is
//! empty by default, which turns the hint off. The hinted program must
//! equal a list entry literally: a symlink is not widened to its target,
//! or to another name for the same file. The path is still canonicalized
//! to confirm it is an existing executable regular file, and the literal
//! entry is what gets spawned so `argv[0]` stays as listed.
//!
//! The control interface (`Invoke`, `InvokeHistory`) never reaches this
//! module: only a click on the card does.

use std::fmt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub enum Rejected {
    /// `exec_allowlist` is empty.
    Disabled,
    Empty,
    Relative(String),
    Missing(String),
    NotAFile(String),
    NotExecutable(String),
    NotAllowed(String),
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => write!(f, "exec_allowlist is empty"),
            Self::Empty => write!(f, "argv is empty"),
            Self::Relative(program) => write!(f, "{program} is not an absolute path"),
            Self::Missing(program) => write!(f, "{program} does not exist"),
            Self::NotAFile(program) => write!(f, "{program} is not a regular file"),
            Self::NotExecutable(program) => write!(f, "{program} is not executable"),
            Self::NotAllowed(program) => write!(f, "{program} is not in exec_allowlist"),
        }
    }
}

/// The literal allowlist path to spawn for `argv`, or why it must not run.
pub fn check(argv: &[String], allowlist: &[String]) -> Result<PathBuf, Rejected> {
    if allowlist.is_empty() {
        return Err(Rejected::Disabled);
    }
    let program = argv.first().ok_or(Rejected::Empty)?;
    let path = Path::new(program);
    if !path.is_absolute() {
        return Err(Rejected::Relative(program.clone()));
    }
    // Canonicalize only to prove the file exists and is a regular
    // executable. Matching and spawning use the literal path so a
    // symlink allowlist is not widened, and argv[0] is preserved.
    let canonical = std::fs::canonicalize(path).map_err(|_| Rejected::Missing(program.clone()))?;
    let metadata = std::fs::metadata(&canonical).map_err(|_| Rejected::Missing(program.clone()))?;
    if !metadata.is_file() {
        return Err(Rejected::NotAFile(program.clone()));
    }
    if metadata.permissions().mode() & 0o111 == 0 {
        return Err(Rejected::NotExecutable(program.clone()));
    }
    let allowed = allowlist.iter().any(|entry| {
        let listed = Path::new(entry);
        listed.is_absolute() && entry == program
    });
    if !allowed {
        return Err(Rejected::NotAllowed(program.clone()));
    }
    Ok(path.to_path_buf())
}

/// Spawns an already-checked program. Swapped out in tests.
pub type Launcher = std::sync::Arc<dyn Fn(&Path, &[String]) + Send + Sync>;

pub fn spawn(program: &Path, args: &[String]) {
    match spawn_reaped(program, args) {
        Ok(_) => eprintln!("den-den-mushi: ran {}", program.display()),
        Err(error) => eprintln!(
            "den-den-mushi: could not run {}: {error}",
            program.display()
        ),
    }
}

/// Start `program` and wait for it on a thread of its own, so an exited
/// child is reaped instead of staying a zombie for the life of the daemon.
/// Returns the child's pid.
fn spawn_reaped(program: &Path, args: &[String]) -> std::io::Result<u32> {
    let mut child = std::process::Command::new(program).args(args).spawn()?;
    let pid = child.id();
    let reaper = std::thread::Builder::new()
        .name("den-den-mushi-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    if let Err(error) = reaper {
        eprintln!(
            "den-den-mushi: could not wait for {}: {error}",
            program.display()
        );
    }
    Ok(pid)
}

/// Startup log line, so a typo in the allowlist is visible.
pub fn describe(allowlist: &[String]) -> Vec<String> {
    if allowlist.is_empty() {
        return vec!["r2-d2-exec-argv is off (exec_allowlist is empty)".into()];
    }
    allowlist
        .iter()
        .map(|entry| {
            let path = Path::new(entry);
            if !path.is_absolute() {
                format!("exec_allowlist ignores {entry}: not an absolute path")
            } else if std::fs::canonicalize(path).is_err() {
                format!("exec_allowlist entry {entry} does not exist")
            } else {
                format!("exec_allowlist allows {entry}")
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    pub(crate) struct Scratch {
        pub dir: PathBuf,
    }

    impl Scratch {
        pub fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "den-den-mushi-exec-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("scratch dir");
            Self { dir }
        }

        pub fn program(&self, name: &str, mode: u32) -> PathBuf {
            let path = self.dir.join(name);
            std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("program");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn s(path: &Path) -> String {
        path.display().to_string()
    }

    #[test]
    fn an_empty_allowlist_rejects_everything() {
        let scratch = Scratch::new("empty");
        let program = scratch.program("tool", 0o755);
        assert_eq!(check(&[s(&program)], &[]), Err(Rejected::Disabled));
        assert_eq!(check(&["/bin/sh".into()], &[]), Err(Rejected::Disabled));
        assert_eq!(check(&[], &[]), Err(Rejected::Disabled));
    }

    #[test]
    fn a_relative_program_is_rejected_even_when_its_name_is_listed() {
        let allow = vec!["/bin/sh".to_string(), "sh".to_string()];
        assert_eq!(
            check(&["sh".into()], &allow),
            Err(Rejected::Relative("sh".into()))
        );
        assert_eq!(
            check(&["./sh".into()], &allow),
            Err(Rejected::Relative("./sh".into()))
        );
        assert_eq!(check(&[], &allow), Err(Rejected::Empty));
    }

    #[test]
    fn a_missing_program_is_rejected() {
        let scratch = Scratch::new("missing");
        let gone = scratch.dir.join("gone");
        assert_eq!(
            check(&[s(&gone)], &[s(&gone)]),
            Err(Rejected::Missing(s(&gone)))
        );
    }

    #[test]
    fn directories_and_non_executables_are_rejected() {
        let scratch = Scratch::new("kind");
        let plain = scratch.program("plain", 0o644);
        assert_eq!(
            check(&[s(&scratch.dir)], &[s(&scratch.dir)]),
            Err(Rejected::NotAFile(s(&scratch.dir)))
        );
        assert_eq!(
            check(&[s(&plain)], &[s(&plain)]),
            Err(Rejected::NotExecutable(s(&plain)))
        );
    }

    #[test]
    fn an_absolute_program_that_is_not_listed_is_rejected() {
        let scratch = Scratch::new("other");
        let listed = scratch.program("listed", 0o755);
        let other = scratch.program("other", 0o755);
        assert_eq!(
            check(&[s(&other)], &[s(&listed)]),
            Err(Rejected::NotAllowed(s(&other)))
        );
    }

    #[test]
    fn a_relative_allowlist_entry_never_matches() {
        let scratch = Scratch::new("relentry");
        let program = scratch.program("tool", 0o755);
        let relative = program
            .strip_prefix("/")
            .expect("absolute temp dir")
            .display()
            .to_string();
        assert_eq!(
            check(&[s(&program)], &[relative]),
            Err(Rejected::NotAllowed(s(&program)))
        );
    }

    #[test]
    fn a_listed_absolute_program_passes_with_its_literal_path() {
        let scratch = Scratch::new("pass");
        let program = scratch.program("tool", 0o755);
        let argv = vec![s(&program), "--flag".into()];
        assert_eq!(check(&argv, &[s(&program)]), Ok(program));
    }

    #[test]
    fn allowing_a_symlink_permits_only_that_literal_path() {
        let scratch = Scratch::new("link");
        let real = scratch.program("real", 0o755);
        let other = scratch.program("other", 0o755);
        let link = scratch.dir.join("link");
        symlink(&real, &link).expect("symlink");
        let other_link = scratch.dir.join("other-link");
        symlink(&real, &other_link).expect("other link");

        // A symlink-to-target matches ONLY the literal allowlisted symlink
        // path, preserving argv[0]. It does not widen to the target binary.
        let spawned = check(&[s(&link)], &[s(&link)]).expect("literal symlink");
        assert_eq!(spawned, link);
        assert_ne!(spawned, real);
        assert_ne!(spawned, std::fs::canonicalize(&real).unwrap());
        // The target binary is not permitted unless it is listed.
        assert_eq!(
            check(&[s(&real)], &[s(&link)]),
            Err(Rejected::NotAllowed(s(&real)))
        );
        // Another symlink to the same target is not permitted.
        assert_eq!(
            check(&[s(&other_link)], &[s(&link)]),
            Err(Rejected::NotAllowed(s(&other_link)))
        );
        // Listing the target does not admit a symlink to it.
        assert_eq!(
            check(&[s(&link)], &[s(&real)]),
            Err(Rejected::NotAllowed(s(&link)))
        );
        // A link to something else does not borrow the allowed name.
        let decoy = scratch.dir.join("decoy");
        symlink(&other, &decoy).expect("decoy");
        assert_eq!(
            check(&[s(&decoy)], &[s(&link)]),
            Err(Rejected::NotAllowed(s(&decoy)))
        );
    }

    #[test]
    fn describe_reports_off_and_bad_entries() {
        assert_eq!(
            describe(&[]),
            vec!["r2-d2-exec-argv is off (exec_allowlist is empty)".to_string()]
        );
        let lines = describe(&["rel".into(), "/definitely/not/here".into()]);
        assert!(lines[0].contains("not an absolute path"));
        assert!(lines[1].contains("does not exist"));
    }

    #[test]
    fn exec_children_are_reaped() {
        let pid = spawn_reaped(Path::new("/bin/true"), &[]).expect("spawn true");
        let proc_dir = PathBuf::from(format!("/proc/{pid}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // A zombie keeps its /proc entry until the parent waits for it.
        while proc_dir.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "child {pid} was not reaped"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(spawn_reaped(Path::new("/nonexistent/den-den-mushi-test"), &[]).is_err());
    }
}
