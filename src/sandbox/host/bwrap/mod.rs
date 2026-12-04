//! The host behind `sandbox-bwrap`: it draws the boundary with bubblewrap.
//!
//! A bwrap session is still one process and two pipes, so the supervisor owns the spawn, the log,
//! the exit and the lifecycle. What this host supplies is the command prefix: read roots become
//! `--ro-bind`, write roots become `--bind`, a denied network becomes `--unshare-net`, and the
//! child runs in new pid, ipc and uts namespaces. `bwrap` is an external binary; the host probes it
//! once, at [`Backend::open`], before a boundary is handed out, and it builds the mount list there
//! too, so an invalid boundary is refused where the operator creates it rather than at the first
//! command.
//!
//! # What is enforced
//!
//! [`Enforcement::filesystem_bounds`](crate::sandbox::Enforcement::filesystem_bounds) is true for
//! both directions. A read list is a whitelist, not a suggestion: the base runtime paths the host
//! needs to start the command are also required to be covered by `Confine::files.read`, so a
//! narrowed boundary cannot quietly gain `/usr` behind the caller's back. An empty read list still
//! means "all", which is [`Files::read`]'s documented default, and an empty write list means every
//! path the boundary can see is writable. Both are the whole host: the first exposes files such as
//! `~/.ssh` to the sandboxed command, and the second lets that command change them. A boundary meant
//! to be narrow names both lists; [`Files::read_only`] keeps the root read-only without narrowing
//! what can be read.
//!
//! The network posture has three enforceable modes. `DenyAll` is a new network namespace with no
//! route out. `AllowList` and `Proxy` use the same namespace, but reach a host-side proxy through a
//! Unix socket bind-mounted into the sandbox; `socat` bridges the sandbox's loopback TCP to that
//! socket, and the proxy applies `NetPolicy::rules` and `NetPolicy::allow_hosts` before dialing.
//! `Proxy` then relays through the `http://` upstream in `NetPolicy::proxy`; an `https://` or
//! `socks5://` upstream is refused as `Unsupported` rather than misread as HTTP. `AllowList` and
//! `Proxy` require `socat` and a shell inside the boundary, probed at `open`; a host without them
//! refuses the mode instead of running without the boundary.
//!
//! # What it does not do
//!
//! It does not allocate a pty, does not impose a deadline, does not cap memory or disk, and does
//! not terminate TLS for `CONNECT` traffic. Those are refused by the shared supervisor or by
//! [`Enforcement::can_enforce`], not silently dropped. The environment allow-list and the output cap
//! are the supervisor's, and are declared as such.
//!
//! # The base runtime
//!
//! `bwrap --tmpfs /` starts from an empty root, and a command cannot run in an empty root. The
//! host therefore binds a small set of runtime paths read-only: `/usr`, `/bin`, `/lib`, `/lib64`,
//! `/etc` and `/nix/store` when they exist. [`Bwrap::base_paths`] reports the set, so an application
//! that narrows `Confine::files.read` can include exactly what the host will require. A base path
//! the read list does not cover is an error at [`Backend::open`], naming the path.

#[cfg(test)]
mod tests;

#[cfg(target_os = "linux")]
mod proxy;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

#[cfg(target_os = "linux")]
use proxy::Proxy;

use super::supervisor::{Spawn, Supervisor};
use crate::error::{Error, ErrorKind, Result};
use crate::sandbox::{
    Backend, BackendCapabilities, Confine, Enforcement, Files, NetMode, NetPolicy, Session,
    SessionFeatures, SessionInfo, SessionManager, SessionSpec,
};

/// The paths a command needs before it can run in an otherwise empty root.
const DEFAULT_BASE: [&str; 6] = ["/usr", "/bin", "/lib", "/lib64", "/etc", "/nix/store"];

/// Where the host-side proxy's socket directory is mounted inside the sandbox.
///
/// Under `/dev`, which bwrap replaces with a tmpfs of its own: a mount point can be created there
/// however read-only the rest of the root is, and a top-level path cannot be created at all when
/// `/` is the host, bound read-only.
const PROXY_DIR: &str = "/dev/purr-kit";

/// Where the sandbox reaches the host's egress proxy.
///
/// The socket is a Unix domain socket under `host_dir`, mounted at `socket` read-only. `socat`
/// listens on `127.0.0.1:port` inside the sandbox and forwards to it, and `shell` is the program
/// that starts `socat` and then execs the session's own argv.
#[derive(Clone)]
struct ProxyEndpoint {
    host_dir: PathBuf,
    socket: String,
    port: u16,
    socat: PathBuf,
    shell: PathBuf,
}

/// A host that draws the boundary with bubblewrap.
///
/// The default binds the runtime paths reported by [`Bwrap::base_paths`] read-only and uses `bwrap`
/// from `PATH`. A deployment that carries its own binary or a different runtime root uses
/// [`Bwrap::binary`] and [`Bwrap::base`].
pub struct Bwrap {
    profile: Arc<Profile>,
}

impl Bwrap {
    /// The host with the default binary and runtime paths.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Arc::new(Profile {
                binary: PathBuf::from("bwrap"),
                base: default_base(),
                proxy: None,
            }),
        }
    }

    /// Use a `bwrap` binary other than the one on `PATH`.
    #[must_use]
    pub fn binary(mut self, binary: impl Into<PathBuf>) -> Self {
        let mut profile = (*self.profile).clone();
        profile.binary = binary.into();
        self.profile = Arc::new(profile);
        self
    }

    /// Replace the runtime paths bound read-only before the session's own read roots.
    ///
    /// An application that narrows `Confine::files.read` must include every path in this list, so
    /// the list is readable before the boundary is built.
    #[must_use]
    pub fn base(mut self, base: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut profile = (*self.profile).clone();
        profile.base = base.into_iter().collect();
        self.profile = Arc::new(profile);
        self
    }

    /// The runtime paths this host will require in `Confine::files.read`.
    #[must_use]
    pub fn base_paths(&self) -> &[PathBuf] {
        &self.profile.base
    }
}

impl Default for Bwrap {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Backend for Bwrap {
    fn capabilities(&self) -> BackendCapabilities {
        self.profile.capabilities()
    }

    async fn open(&self, confine: &Confine) -> Result<Arc<dyn SessionManager>> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = confine;
            Err(
                Error::unsupported("bwrap is a Linux host, and this build is not running on Linux")
                    .at("bwrap"),
            )
        }

        #[cfg(target_os = "linux")]
        {
            // The probe and the supervisor both spawn tasks, and `tokio::spawn` outside a runtime
            // panics rather than failing. Checked first so this host answers what the local host
            // answers, at the point a caller can still choose another backend.
            if tokio::runtime::Handle::try_current().is_err() {
                return Err(Error::unsupported(
                    "this host runs sessions on a tokio runtime, so it cannot be opened without one",
                )
                .at("runtime"));
            }
            validate_net(&confine.net)?;
            // The mount list is the boundary, so it is built here as well as in `argv`: a read list
            // that does not cover a runtime path is refused where the boundary is created, not on
            // the first command. The same call also refuses a write set outside its read set.
            let files = confine.files.normalized()?;
            self.profile.mounts(&files)?;
            // The namespace probe is the same one a real session asks for, so a host that can start
            // bwrap but cannot open the namespaces fails here rather than on the first command.
            probe(&self.profile.binary, confine.net.mode).await?;

            if matches!(confine.net.mode, NetMode::AllowList | NetMode::Proxy) {
                // The bridge tools are probed inside the boundary the session will run in, not just
                // on the host: a `socat` the read list hides is not a `socat` this session can use.
                let tools = probe_tools(self.profile.as_ref(), confine).await?;
                let proxy = Proxy::start(&confine.net)?;
                let mut profile = (*self.profile).clone();
                profile.proxy = Some(proxy.endpoint(tools.socat, tools.shell));
                let spawn: Arc<dyn Spawn> = Arc::new(profile);
                let inner = Supervisor::new(spawn).open(confine).await?;
                return Ok(Arc::new(Managed { inner, proxy }));
            }

            let spawn: Arc<dyn Spawn> = Arc::clone(&self.profile) as Arc<dyn Spawn>;
            Supervisor::new(spawn).open(confine).await
        }
    }
}

/// A manager with an egress proxy whose lifetime is the boundary's.
#[cfg(target_os = "linux")]
struct Managed {
    inner: Arc<dyn SessionManager>,
    proxy: Proxy,
}

#[cfg(target_os = "linux")]
#[async_trait]
impl SessionManager for Managed {
    async fn start(&self, spec: SessionSpec) -> Result<Box<dyn Session>> {
        self.inner.start(spec).await
    }

    async fn list(&self) -> Result<Vec<SessionInfo>> {
        self.inner.list().await
    }

    async fn terminate(&self, id: &str) -> Result<()> {
        self.inner.terminate(id).await
    }

    async fn close(&self) -> Result<()> {
        let result = self.inner.close().await;
        self.proxy.stop();
        result
    }
}

#[cfg(target_os = "linux")]
impl Drop for Managed {
    fn drop(&mut self) {
        self.proxy.stop();
    }
}

/// The host's half of the supervisor: its claims, and the bwrap command line.
#[derive(Clone)]
struct Profile {
    binary: PathBuf,
    base: Vec<PathBuf>,
    proxy: Option<ProxyEndpoint>,
}

impl Profile {
    /// The mounts a bwrap session gets, before the host adds the proxy's socket directory.
    ///
    /// A write root is bound after the read roots that cover it, so it is writable where the
    /// boundary says so and read-only everywhere else.
    fn mounts(&self, files: &Files) -> Result<Vec<String>> {
        let mut argv = Vec::new();
        // An empty read list means "all", and an empty write list means all of it is writable. Those
        // are one mount of the host root, read-only or writable; a narrowed boundary starts from an
        // empty root and adds each root explicitly, after checking the runtime paths are among them.
        if files.read.is_empty() {
            let flag = if !files.read_only && files.write.is_empty() {
                "--bind"
            } else {
                "--ro-bind"
            };
            bind(&mut argv, flag, Path::new("/"));
        } else {
            argv.extend(["--tmpfs", "/"].map(str::to_owned));
            for base in &self.base {
                if !base.exists() {
                    continue;
                }
                if !covered(&files.read, base) {
                    return Err(Error::invalid(format!(
                        "Confine::files.read must cover the bwrap runtime path {:?}",
                        base.display()
                    ))
                    .at("files.read"));
                }
                bind(&mut argv, "--ro-bind", base);
            }
            for read in &files.read {
                bind(&mut argv, "--ro-bind", Path::new(read));
            }
        }

        if !files.read_only {
            // A write root is a bind like any other, including `/tmp`: a tmpfs over it would be a
            // write the boundary did not name, and would hide the host path the boundary did name.
            for write in &files.write {
                bind(&mut argv, "--bind", Path::new(write));
            }
        }

        argv.extend(["--proc", "/proc"].map(str::to_owned));
        argv.extend(["--dev", "/dev"].map(str::to_owned));
        Ok(argv)
    }
}

impl Spawn for Profile {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            enforcement: Enforcement {
                // The environment and the output cap are the supervisor's, not bwrap's. The file
                // boundary is the mounts this host builds; the network postures are a new network
                // namespace, with a host-side proxy for the two that need one.
                env_allow_list: true,
                net_modes: vec![NetMode::DenyAll, NetMode::AllowList, NetMode::Proxy],
                max_output_bytes: true,
                filesystem_bounds: true,
                ..Enforcement::default()
            },
            features: SessionFeatures {
                signal: true,
                ..SessionFeatures::default()
            },
        }
    }

    fn argv(&self, spec: &SessionSpec, confine: &Confine) -> Result<Vec<String>> {
        let files = confine.files.normalized()?;

        if spec.argv.is_empty() {
            return Err(Error::invalid("a session needs a command").at("argv"));
        }
        validate_net(&confine.net)?;
        // `open` starts a proxy for the two modes that need one. A profile without it would be a
        // boundary this host forgot to build, so it is refused rather than run with no egress
        // boundary at all.
        if matches!(confine.net.mode, NetMode::AllowList | NetMode::Proxy) && self.proxy.is_none() {
            return Err(Error::unsupported(
                "this bwrap host has no egress proxy, so it cannot enforce this network mode",
            )
            .at("net.mode"));
        }

        let work_dir = match &spec.options.work_dir {
            Some(work_dir) => {
                if !Path::new(work_dir).is_absolute() {
                    return Err(Error::invalid(
                        "a bwrap session's working directory must be absolute",
                    )
                    .at("options.work_dir"));
                }
                if !files.read.is_empty()
                    && !covered(&files.read, Path::new(work_dir))
                    && !covered(&files.write, Path::new(work_dir))
                {
                    return Err(Error::invalid(
                        "the working directory is outside this boundary's readable roots",
                    )
                    .at("options.work_dir"));
                }
                Some(work_dir)
            }
            None => None,
        };

        let mut argv = vec![self.binary.to_string_lossy().into_owned()];
        argv.extend(namespace_args(confine.net.mode));
        argv.extend(self.mounts(&files)?);

        // A profile that carries a proxy endpoint is only built for the two modes that use it. A
        // profile passed to `argv` for another mode must not gain the mount or the environment.
        let proxy = if matches!(confine.net.mode, NetMode::AllowList | NetMode::Proxy) {
            self.proxy.as_ref()
        } else {
            None
        };

        // The proxy's socket directory is the host's, not the caller's: it is mounted read-only so
        // a read-only boundary does not gain a writable hole. It is mounted after `--dev`, which is
        // the writable parent its mount point is created in.
        if let Some(proxy) = proxy {
            argv.push("--ro-bind".to_owned());
            argv.push(proxy.host_dir.to_string_lossy().into_owned());
            argv.push(PROXY_DIR.to_owned());
        }

        if let Some(work_dir) = work_dir {
            argv.push("--chdir".to_owned());
            argv.push(work_dir.clone());
        }

        match proxy {
            Some(proxy) => {
                let url = format!("http://127.0.0.1:{}", proxy.port);
                for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
                    argv.push("--setenv".to_owned());
                    argv.push(name.to_owned());
                    argv.push(url.clone());
                }
                argv.push("--setenv".to_owned());
                argv.push("NO_PROXY".to_owned());
                argv.push("127.0.0.1,localhost".to_owned());

                argv.push("--".to_owned());
                argv.push(proxy.shell.to_string_lossy().into_owned());
                argv.push("-c".to_owned());
                argv.push(format!(
                    "{} TCP-LISTEN:{},bind=127.0.0.1,reuseaddr,fork UNIX-CONNECT:{} >/dev/null 2>&1 & exec \"$@\"",
                    shell_quote(&proxy.socat),
                    proxy.port,
                    shell_quote(Path::new(&proxy.socket)),
                ));
                argv.push("purr-kit-proxy".to_owned());
                // The bridge shell runs with the session's environment, which is empty, so its
                // `exec` would search a `PATH` that is not there. The host resolves a bare program
                // against its own `PATH` before it execs, so the bridge is handed that answer.
                argv.push(resolved(&spec.argv[0]));
                argv.extend(spec.argv.iter().skip(1).cloned());
            }
            None => {
                argv.push("--".to_owned());
                argv.extend(spec.argv.iter().cloned());
            }
        }
        Ok(argv)
    }
}

/// The path a bare program names on this host, or the name itself when it names nothing.
///
/// The lookup is the one the host's own spawn does for a program without a slash, made here because
/// the bridge shell cannot make it: its environment, and so its `PATH`, is the session's.
fn resolved(program: &str) -> String {
    if program.contains('/') {
        return program.to_owned();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .map_or_else(
            || program.to_owned(),
            |found| found.to_string_lossy().into_owned(),
        )
}

fn default_base() -> Vec<PathBuf> {
    DEFAULT_BASE
        .into_iter()
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect()
}

fn bind(argv: &mut Vec<String>, flag: &str, path: &Path) {
    let path = path.to_string_lossy().into_owned();
    argv.push(flag.to_owned());
    argv.push(path.clone());
    argv.push(path);
}

/// Whether one of the roots covers `path` as a subtree.
fn covered(roots: &[String], path: &Path) -> bool {
    let path = path.to_string_lossy();
    roots.iter().any(|root| {
        root == "/"
            || path == root.as_str()
            || (path.starts_with(root) && path.as_bytes().get(root.len()) == Some(&b'/'))
    })
}

/// The network combinations this host can keep, and the ones it refuses before a process exists.
fn validate_net(net: &NetPolicy) -> Result<()> {
    let listed = !net.allow_hosts.is_empty() || !net.rules.is_empty();
    match net.mode {
        NetMode::Default => {
            if listed || net.proxy.is_some() {
                return Err(Error::unsupported(
                    "bwrap cannot enforce network rules without a network mode",
                )
                .at("net"));
            }
        }
        NetMode::DenyAll => {
            if listed || net.proxy.is_some() {
                return Err(Error::invalid(
                    "a denied network cannot also carry allow-list rules or a proxy",
                )
                .at("net"));
            }
        }
        NetMode::AllowList => {
            if net.proxy.is_some() {
                return Err(
                    Error::invalid("an allow-list network cannot also name a proxy")
                        .at("net.proxy"),
                );
            }
        }
        NetMode::Proxy => {
            if net.proxy.is_none() {
                return Err(Error::invalid("proxy mode needs net.proxy").at("net.proxy"));
            }
        }
    }
    Ok(())
}

/// The namespaces every bwrap session gets.
fn namespace_args(mode: NetMode) -> Vec<String> {
    let mut argv: Vec<String> = [
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
    ]
    .map(str::to_owned)
    .to_vec();
    // `Default` leaves networking to the host. The three postures this host can enforce all need a
    // namespace, even when a host-side proxy is the only thing reachable inside it.
    if mode != NetMode::Default {
        argv.push("--unshare-net".to_owned());
    }
    argv.extend(["--cap-drop", "ALL"].map(str::to_owned));
    argv
}

/// Quote one path for the shell that starts the bridge.
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// The bridge tools a proxy mode needs inside the sandbox.
#[cfg(target_os = "linux")]
struct ProxyTools {
    socat: PathBuf,
    shell: PathBuf,
}

/// Prove that the sandbox can run `socat` and a shell before a session asks it to.
///
/// The check runs inside the same mounts the session will have, so a `socat` the read list hides is
/// refused here. That is the difference between a boundary and a hope: a host with the binary on
/// `PATH` but not inside the empty root cannot enforce `AllowList` or `Proxy`.
#[cfg(target_os = "linux")]
async fn probe_tools(profile: &Profile, confine: &Confine) -> Result<ProxyTools> {
    let files = confine.files.normalized()?;
    let socat = find_program("socat").ok_or_else(|| {
        Error::unsupported(
            "allow-list and proxy network modes need the `socat` bridge, and this host has no socat on PATH",
        )
        .at("net.mode")
    })?;
    let shell = find_program("sh").unwrap_or_else(|| PathBuf::from("/bin/sh"));

    let mut command = tokio::process::Command::new(&profile.binary);
    command.args(namespace_args(confine.net.mode));
    command.args(profile.mounts(&files)?);
    command.arg("--");
    command.arg(&shell);
    command.arg("-c");
    command.arg(format!(
        "test -x {} && test -x {}",
        shell_quote(&shell),
        shell_quote(&socat)
    ));

    let output = command.output().await.map_err(|error| {
        Error::new(
            ErrorKind::Unavailable,
            format!("bwrap could not probe the egress bridge tools: {error}"),
        )
        .at("bwrap")
    })?;
    if output.status.success() {
        return Ok(ProxyTools { socat, shell });
    }
    Err(Error::unsupported(format!(
        "allow-list and proxy network modes need `socat` and a shell inside the sandbox, and this boundary cannot run them: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
    .at("net.mode"))
}

/// Find a program on this host and resolve its symlinks.
///
/// A NixOS profile puts `socat` under `/run/current-system/sw/bin` and its target under `/nix/store`;
/// the base runtime binds the store, not `/run`, so the resolved path is the one the sandbox can
/// actually execute.
#[cfg(target_os = "linux")]
fn find_program(name: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|dir| dir.join(name)));
    }
    for dir in [
        "/usr/bin",
        "/bin",
        "/usr/local/bin",
        "/run/current-system/sw/bin",
    ] {
        candidates.push(PathBuf::from(dir).join(name));
    }
    candidates.into_iter().find_map(|candidate| {
        if !candidate.is_file() {
            return None;
        }
        Some(std::fs::canonicalize(&candidate).unwrap_or(candidate))
    })
}

/// Prove that bwrap can actually open the namespaces this host asks for.
///
/// A binary on `PATH` is not enough: a container without user namespaces, a kernel that disables
/// them, or a setuid installation the host cannot use all answer `--version` and fail the first
/// session. The probe runs the same namespace flags as a real call, with the host root mounted
/// read-only, so `open` fails where an operator can act on it instead of on the first command.
///
/// It takes the mode and calls [`namespace_args`] rather than repeating the flags, so a flag added
/// to a session is a flag `open` has already run.
#[cfg(target_os = "linux")]
async fn probe(binary: &Path, mode: NetMode) -> Result<()> {
    let mut command = tokio::process::Command::new(binary);
    command.args(namespace_args(mode));
    command.args([
        "--ro-bind",
        "/",
        "/",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--",
        "true",
    ]);

    let output = command.output().await.map_err(|error| {
        Error::new(
            ErrorKind::Unavailable,
            format!("bwrap could not be started: {error}"),
        )
        .at("bwrap")
    })?;
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(Error::new(
        ErrorKind::Unsupported,
        format!(
            "bwrap could not open a session on this host: {}",
            stderr.trim()
        ),
    )
    .at("bwrap"))
}
