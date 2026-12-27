//! The agent CLIs: how each one is found, checked, confined and called.
//!
//! Each CLI has a private home that it can write to, so nothing in it is trusted: this program
//! keeps only the login file between uses and never uses the content of a file inside it, except
//! to refuse a home in which the owner put a database.

use super::{
    home::{in_config, PrivateHome},
    process::{execute, inspect, interrupted, Finished, Spawn},
    proxy::{Hosts, Proxy},
    sandbox::{supported, Sandbox},
    CancelToken, Capabilities, Provider, ProviderError, Request,
};
use crate::{
    artifacts::MAX_ARTIFACT_BYTES,
    protocol::{Egress, Phase, ProviderInfo},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a check waits while another process uses the private home.
const LOCK_PATIENCE: Duration = Duration::from_secs(2);
const MAX_VERSION_BYTES: usize = 64;

// Claude Code is a Bun program, which aborts unless it can read all of /proc.
const READ: [&str; 12] = [
    "/usr/lib",
    "/usr/share",
    "/lib",
    "/lib64",
    "/etc/ssl",
    "/etc/ld.so.cache",
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/localtime",
    "/dev/urandom",
    "/proc",
];
const WRITE: &str = "/dev/null";
const LOADERS: [&str; 2] = ["/lib64/ld-linux-x86-64.so.2", "/lib/ld-linux-aarch64.so.1"];

const UPSTREAM_PROXY: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Everything that differs between CLIs. Verified by real runs of `verified_version`.
#[derive(Clone, Copy)]
pub struct CliSpec {
    pub agent: &'static str,
    pub binary: &'static str,
    pub verified_version: &'static str,
    pub draft_args: &'static [&'static str],
    pub review_args: &'static [&'static str],
    /// The only hosts that reviews may reach.
    pub hosts: &'static [&'static str],
    /// Prints the login type. It must work without network access.
    pub login_args: &'static [&'static str],
    /// Whether the output of `login_args` confirms a subscription. Any doubt means no.
    pub is_subscription: fn(&Finished) -> bool,
    /// The only file in the private home that is kept between uses.
    pub login_file: &'static str,
    /// What the owner runs once to log in.
    pub login_command: &'static str,
    /// Names the private home in addition to `HOME`.
    pub home_variable: Option<&'static str>,
    pub env: &'static [(&'static str, &'static str)],
    /// Set if the CLI starts other programs of its own package, which is then executable as a
    /// whole. The binary must be in `bin/` of a directory that holds this file.
    pub package_marker: Option<&'static str>,
    /// Why the CLI must not be started at all.
    pub disabled: Option<&'static str>,
}

macro_rules! claude_args {
    ($tools:literal) => {
        &[
            "-p",
            "--safe-mode",
            "--tools",
            $tools,
            "--allowedTools",
            $tools,
            "--disallowedTools",
            "mcp__*",
            "--strict-mcp-config",
            "--permission-mode",
            "dontAsk",
            "--no-session-persistence",
            "--output-format",
            "text",
        ]
    };
}

// `code_mode_host` stays enabled because web search needs it.
macro_rules! codex_args {
    ($search:literal) => {
        &[
            "exec",
            "--sandbox",
            "read-only",
            "--ephemeral",
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
            "--web-search",
            $search,
            "--disable",
            "shell_tool",
            "--disable",
            "unified_exec",
            "--disable",
            "apps",
            "--disable",
            "plugins",
            "--disable",
            "hooks",
            "--disable",
            "multi_agent",
            "--disable",
            "browser_use",
            "--disable",
            "browser_use_external",
            "--disable",
            "browser_use_full_cdp_access",
            "--disable",
            "in_app_browser",
            "--disable",
            "computer_use",
            "--disable",
            "image_generation",
            "--disable",
            "goals",
            "-",
        ]
    };
}

pub const SPECS: [CliSpec; 3] = [
    CliSpec {
        agent: "claude",
        binary: "claude",
        verified_version: "2.1.358",
        draft_args: claude_args!("WebSearch,WebFetch"),
        review_args: claude_args!("WebSearch"),
        // The second one is only for renewing an expired login.
        hosts: &["api.anthropic.com", "platform.claude.com"],
        login_args: &["auth", "status"],
        is_subscription: claude_subscription,
        login_file: ".credentials.json",
        login_command: "claude auth login",
        home_variable: Some("CLAUDE_CONFIG_DIR"),
        env: &[
            ("DISABLE_TELEMETRY", "1"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ],
        package_marker: None,
        disabled: None,
    },
    CliSpec {
        agent: "codex",
        binary: "codex",
        verified_version: "0.180.0",
        draft_args: codex_args!("live"),
        review_args: codex_args!("cached"),
        hosts: &["chatgpt.com", "auth.openai.com"],
        login_args: &["login", "status"],
        is_subscription: codex_subscription,
        login_file: "auth.json",
        login_command: "codex login",
        home_variable: Some("CODEX_HOME"),
        env: &[],
        package_marker: Some("codex-package.json"),
        disabled: None,
    },
    CliSpec {
        agent: "antigravity",
        binary: "agy",
        verified_version: "1.6.3",
        draft_args: &[],
        review_args: &[],
        hosts: &[],
        login_args: &[],
        is_subscription: |_| false,
        login_file: "",
        login_command: "",
        home_variable: None,
        env: &[],
        package_marker: None,
        disabled: Some(
            "it must listen on a local port, which the sandbox denies \
             (https://github.com/richizo/open-colloquium/issues/4)",
        ),
    },
];

fn claude_subscription(status: &Finished) -> bool {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&status.stdout) else {
        return false;
    };
    status.success && json["loggedIn"] == true && json["authMethod"] == "claude.ai"
}

/// Reads both streams, because the status may be printed on standard error.
fn codex_subscription(status: &Finished) -> bool {
    let lines = status.stdout.lines().chain(status.stderr.lines());
    let mut logins = lines
        .map(str::trim)
        .filter(|line| line.to_lowercase().contains("logged in"))
        .peekable();
    status.success
        && logins.peek().is_some()
        && logins.all(|line| line == "Logged in using ChatGPT")
}

impl CliSpec {
    /// `home` is the CLI's private home and `binary` its resolved executable.
    pub fn sandbox(&self, home: &Path, binary: &Path) -> Result<Sandbox, String> {
        let existing = |paths: &[&str]| -> Vec<PathBuf> {
            let paths = paths.iter().map(PathBuf::from);
            paths.filter(|path| path.exists()).collect()
        };
        let mut execute = existing(&LOADERS);
        execute.push(match self.package_marker {
            None => binary.to_path_buf(),
            Some(marker) => package(binary, marker)
                .ok_or_else(|| format!("{} is not inside its own package", binary.display()))?,
        });
        Ok(Sandbox {
            read: existing(&READ),
            write: vec![home.to_path_buf(), WRITE.into()],
            execute,
            port: None,
        })
    }

    /// A confined call. Without a proxy port the child has no network at all.
    fn spawn(
        &self,
        binary: &Path,
        home: &Path,
        scratch: &Path,
        args: &[&str],
        prompt: &str,
        port: Option<u16>,
    ) -> Result<Spawn, String> {
        let home_text = home.to_str().ok_or("the private home is not UTF-8")?;
        let homes = ["HOME"].into_iter().chain(self.home_variable);
        let mut env: Vec<_> = homes.map(|name| (name.into(), home_text.into())).collect();
        env.extend(self.env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        Ok(Spawn {
            program: binary.to_path_buf(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            stdin: prompt.into(),
            scratch: scratch.to_path_buf(),
            env,
            sandbox: Sandbox {
                port,
                ..self.sandbox(home, binary)?
            },
            group_file: None,
        })
    }

    fn login_help(&self, home: &Path) -> String {
        let quote = |path: &Path| shell_quote(&path.display().to_string());
        let parent = home.parent().unwrap_or(home);
        let variable = self.home_variable.unwrap_or("HOME");
        format!(
            "To log in once, run: mkdir -m 700 -p {} {home} && {variable}={home} {}",
            quote(parent),
            self.login_command,
            home = quote(home),
        )
    }
}

pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Without the marker, a binary in `~/bin` or `/usr/bin` would open the home directory or all
/// of `/usr` to the child.
fn package(binary: &Path, marker: &str) -> Option<PathBuf> {
    let bin = binary.parent().filter(|dir| dir.ends_with("bin"))?;
    let package = bin.parent()?;
    package
        .join(marker)
        .is_file()
        .then(|| package.to_path_buf())
}

/// A private directory that is removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> io::Result<Self> {
        // Removal refuses a parent that is a link, which `TMPDIR` may be.
        let parent = env::temp_dir().canonicalize()?;
        let path = parent.join(format!("open-colloquium-job-{}", Uuid::new_v4()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        let _ = super::tree::remove_tree(&self.0);
        #[cfg(not(target_os = "linux"))]
        let _ = fs::remove_dir(&self.0);
    }
}

/// `$XDG_CONFIG_HOME/open-colloquium/<agent>`, or the same under `~/.config`.
pub fn private_home(agent: &str) -> Option<PathBuf> {
    let absolute = |name| {
        let path = PathBuf::from(env::var_os(name)?);
        path.is_absolute().then_some(path)
    };
    let config = absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))?;
    Some(in_config(&config, agent))
}

/// Everything that some agent CLI can read, write or execute as installed now, and all private
/// homes. The owner's data must not be there.
pub fn open_to_agents() -> Vec<PathBuf> {
    let env_path = env::var_os("PATH").unwrap_or_default();
    // As in `CliSpec::sandbox`, which leaves out what does not exist, such as a broken link.
    let mut open: Vec<_> = READ.iter().map(PathBuf::from).collect();
    open.retain(|path| path.exists());
    for spec in &SPECS {
        let Some(home) = private_home(spec.agent) else {
            continue;
        };
        if spec.disabled.is_none() {
            let binary = find_binary(spec.binary, &env_path);
            let sandbox = binary.and_then(|binary| spec.sandbox(&home, &binary).ok());
            if let Some(sandbox) = sandbox {
                open.extend([sandbox.read, sandbox.write, sandbox.execute].concat());
            }
        }
        open.extend(home.parent().map(Path::to_path_buf));
    }
    open
}

/// The first executable file with this name, with links resolved. Relative entries are skipped:
/// they would run whatever the current directory holds.
fn find_binary(name: &str, path: &OsStr) -> Option<PathBuf> {
    env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.join(name).canonicalize().ok())
        .find(|file| is_executable(file))
}

fn is_executable(file: &Path) -> bool {
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::mode(&metadata) & 0o111 == 0 {
        return false;
    }
    metadata.is_file()
}

/// The job proxy connects directly, so it would silently go around the owner's own proxy.
fn upstream_proxy() -> Option<&'static str> {
    UPSTREAM_PROXY
        .into_iter()
        .find(|name| env::var_os(name).is_some_and(|value: OsString| !value.is_empty()))
}

/// The version is shown and recorded, so only a short plain word is accepted.
fn parse_version(output: &str) -> Option<&str> {
    output.split_whitespace().find(|word| {
        word.starts_with(|c: char| c.is_ascii_digit())
            && word.len() <= MAX_VERSION_BYTES
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    })
}

/// What is known about one installed CLI. `problem` keeps it from being used.
pub struct Diagnosis {
    pub agent: &'static str,
    pub binary: Option<PathBuf>,
    pub version: Option<String>,
    pub verified_version: &'static str,
    pub home: PathBuf,
    pub subscription_login: bool,
    pub problem: Option<String>,
}

impl Diagnosis {
    pub fn is_verified_version(&self) -> bool {
        self.version.as_deref() == Some(self.verified_version)
    }
}

/// Runs the CLI's version and login status commands, confined and without network. No model is
/// called. `home` is the CLI's private home, which is emptied except for the login file.
pub fn diagnose(spec: &CliSpec, env_path: &OsStr, home: &Path) -> Diagnosis {
    let mut diagnosis = Diagnosis {
        agent: spec.agent,
        binary: find_binary(spec.binary, env_path),
        version: None,
        verified_version: spec.verified_version,
        home: home.to_path_buf(),
        subscription_login: false,
        problem: None,
    };
    diagnosis.problem = check(spec, &mut diagnosis).err();
    diagnosis
}

fn check(spec: &CliSpec, diagnosis: &mut Diagnosis) -> Result<(), String> {
    if let Some(reason) = spec.disabled {
        return Err(format!("disabled: {reason}"));
    }
    let binary = diagnosis
        .binary
        .as_deref()
        .ok_or_else(|| format!("{} was not found on PATH", spec.binary))?;
    if let Some(name) = upstream_proxy() {
        return Err(format!(
            "{name} is set, and real providers do not support an upstream proxy yet"
        ));
    }
    supported().map_err(|error| format!("{error:#}"))?;

    // An empty home is enough here, so the version is known even before the first login.
    let scratch = Scratch::new().map_err(|_| "no scratch directory could be created")?;
    let version = spec
        .spawn(
            binary,
            scratch.path(),
            scratch.path(),
            &["--version"],
            "",
            None,
        )
        .and_then(|spawn| inspect(&spawn, CHECK_TIMEOUT, &CancelToken::default()).map_err(describe))
        .map_err(|error| format!("its version could not be read: {error}"))?;
    diagnosis.version = parse_version(&version.stdout)
        .filter(|_| version.success)
        .map(str::to_owned);
    if diagnosis.version.is_none() {
        return Err("its version could not be read".into());
    }

    let help = spec.login_help(&diagnosis.home);
    if !diagnosis.home.exists() {
        let home = diagnosis.home.display();
        return Err(format!("the private home {home} is missing. {help}"));
    }
    let started = Instant::now();
    let home = PrivateHome::enter(&diagnosis.home, spec.agent, spec.login_file, || {
        started.elapsed() < LOCK_PATIENCE
    })?;
    let cancel = CancelToken::default();
    diagnosis.subscription_login = has_subscription(spec, binary, &home, CHECK_TIMEOUT, &cancel)
        .map_err(|error| format!("its login could not be checked: {}", describe(error)))?;
    if !diagnosis.subscription_login {
        return Err(format!(
            "no subscription login was confirmed in {}. {help}",
            home.path().display()
        ));
    }
    Ok(())
}

fn describe(error: ProviderError) -> String {
    match error {
        ProviderError::Failed(category) => category,
        ProviderError::Timeout => "timed out".into(),
        ProviderError::Cancelled => "cancelled".into(),
    }
}

/// Runs the login status command. It writes to the home, which must be cleaned afterwards.
fn has_subscription(
    spec: &CliSpec,
    binary: &Path,
    home: &PrivateHome,
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<bool, ProviderError> {
    let failed = |category: &str| ProviderError::Failed(category.into());
    let scratch = Scratch::new().map_err(|_| failed("scratch directory unavailable"))?;
    let mut spawn = spec
        .spawn(
            binary,
            home.path(),
            scratch.path(),
            spec.login_args,
            "",
            None,
        )
        .map_err(|_| failed("installation changed"))?;
    spawn.group_file = Some(home.group_file());
    let status = inspect(&spawn, timeout.min(CHECK_TIMEOUT), cancel)?;
    Ok((spec.is_subscription)(&status))
}

/// A provider for a CLI that `diagnose` found usable.
pub fn provider(
    spec: &CliSpec,
    diagnosis: &Diagnosis,
    allow_unverified: bool,
) -> Result<Box<dyn Provider>, String> {
    let agent = spec.agent;
    if diagnosis.agent != agent {
        return Err(format!("the diagnosis is not for {agent}"));
    }
    if let Some(problem) = &diagnosis.problem {
        return Err(format!("{agent}: {problem}"));
    }
    let (Some(binary), Some(version), true) = (
        &diagnosis.binary,
        &diagnosis.version,
        diagnosis.subscription_login,
    ) else {
        return Err(format!("{agent}: the checks are incomplete"));
    };
    if !allow_unverified && !diagnosis.is_verified_version() {
        return Err(format!(
            "{agent}: version {version} is not the verified {}; \
             --allow-unverified-version accepts it",
            spec.verified_version
        ));
    }
    Ok(Box::new(CliProvider {
        spec: *spec,
        binary: binary.clone(),
        version: version.clone(),
        home: diagnosis.home.clone(),
    }))
}

struct CliProvider {
    spec: CliSpec,
    binary: PathBuf,
    version: String,
    home: PathBuf,
}

impl Provider for CliProvider {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            max_output_bytes: MAX_ARTIFACT_BYTES,
        }
    }

    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            name: self.spec.agent.into(),
            version: self.version.clone(),
        }
    }

    fn is_fake(&self) -> bool {
        false
    }

    fn run(
        &self,
        request: &Request,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<String, ProviderError> {
        self.run_recorded(request, timeout, cancel).0
    }

    fn run_recorded(
        &self,
        request: &Request,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> (Result<String, ProviderError>, Option<Egress>) {
        let mut egress = None;
        let result = self.call(request, timeout, cancel, &mut egress);
        (result, egress)
    }
}

impl CliProvider {
    fn call(
        &self,
        request: &Request,
        timeout: Duration,
        cancel: &CancelToken,
        egress: &mut Option<Egress>,
    ) -> Result<String, ProviderError> {
        // Errors end up in the event log, so they carry a category and no path.
        let failed = |category: &str| ProviderError::Failed(category.into());
        let started = Instant::now();
        let stopped = || cancel.is_cancelled() || interrupted();
        let in_time = || started.elapsed() < timeout;
        let home = PrivateHome::enter(&self.home, self.spec.agent, self.spec.login_file, || {
            in_time() && !stopped()
        })
        .map_err(|_| match (stopped(), in_time()) {
            (true, _) => ProviderError::Cancelled,
            (_, false) => ProviderError::Timeout,
            _ => failed("private home is not safe"),
        })?;
        let left = || timeout.saturating_sub(started.elapsed());
        // An earlier job could have replaced the login with another one.
        if !has_subscription(&self.spec, &self.binary, &home, left(), cancel)? {
            return Err(failed("login is not a subscription"));
        }
        home.clean()
            .map_err(|_| failed("private home is not safe"))?;
        let (args, hosts) = match request.phase {
            Phase::Draft => (self.spec.draft_args, Hosts::AnyPublic),
            Phase::Review => {
                let hosts = self.spec.hosts.iter().map(|host| host.to_string());
                (self.spec.review_args, Hosts::Only(hosts.collect()))
            }
        };
        let scratch = Scratch::new().map_err(|_| failed("scratch directory unavailable"))?;
        let proxy = Proxy::start(hosts).map_err(|_| failed("proxy unavailable"))?;
        let mut spawn = self
            .spec
            .spawn(
                &self.binary,
                home.path(),
                scratch.path(),
                args,
                &request.prompt,
                Some(proxy.port()),
            )
            .map_err(|_| failed("installation changed"))?;
        spawn.group_file = Some(home.group_file());
        home.hide_last_uses(SPECS.iter().map(|spec| (spec.agent, spec.login_file)));
        let result = execute(&spawn, left(), cancel);
        *egress = Some(proxy.finish());
        result
    }
}
