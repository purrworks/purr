//! The host-side egress proxy behind `AllowList` and `Proxy`.
//!
//! A sandbox cannot have a host allow-list of its own: bwrap can unshare a network namespace but has
//! no proxy, and seatbelt's own network filters would put the resolver inside the sandbox. This
//! module supplies that half on the host. It answers `CONNECT` and absolute-form HTTP, applies
//! [`NetPolicy::rules`] and [`NetPolicy::allow_hosts`] before dialing, and then either connects
//! directly (`AllowList`) or relays through [`NetPolicy::proxy`] (`Proxy`).
//!
//! One policy implementation serves two transports. bwrap reaches it over a Unix socket, through a
//! `socat` bridge from loopback, and the socket's directory is reachable only by this user. seatbelt
//! reaches it over loopback directly, so a request there must carry the per-boundary token in
//! `Proxy-Authorization`: without it, any other process running as this user could speak for the
//! boundary.
//!
//! Nothing here is a general-purpose proxy: there is no `socks5`, no TLS interception and no
//! upstream authentication. A policy that asks for one is refused where the boundary is built, never
//! run with the part this module does not implement silently missing.
//!
//! One connection carries one request. A body is forwarded to the `Content-Length` it declares and no
//! further, a chunked body is refused, and whatever a client pipelines behind a request is dropped
//! rather than relayed: in `Proxy` mode the server is an HTTP proxy, which would dial whatever those
//! bytes named, past every rule this module applied.

use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

// The Unix transport is bwrap's alone, so what only it needs is imported under that host's gate.
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use std::path::PathBuf;
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use tokio::net::UnixListener;
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use tokio::sync::watch;
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use tokio::task::{JoinHandle, JoinSet};

#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use crate::error::ErrorKind;
use crate::error::{Error, Result};
use crate::sandbox::{NetAction, NetMode, NetPolicy, NetRule};

/// Where the host-side proxy's socket directory is mounted inside the sandbox.
///
/// Under `/dev`, which bwrap replaces with a tmpfs of its own: a mount point can be created there
/// however read-only the rest of the root is, and a top-level path cannot be created at all when
/// `/` is the host, bound read-only.
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
pub(in crate::sandbox::host) const PROXY_DIR: &str = "/dev/purr-kit";

/// Where the sandbox reaches the host's egress proxy.
///
/// The socket is a Unix domain socket under `host_dir`, mounted at `socket` read-only. `socat`
/// listens on `127.0.0.1:port` inside the sandbox and forwards to it, and `shell` is the program
/// that starts `socat` and then execs the session's own argv.
#[derive(Clone)]
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
pub(in crate::sandbox::host) struct ProxyEndpoint {
    pub(in crate::sandbox::host) host_dir: PathBuf,
    pub(in crate::sandbox::host) socket: String,
    pub(in crate::sandbox::host) port: u16,
    pub(in crate::sandbox::host) socat: PathBuf,
    pub(in crate::sandbox::host) shell: PathBuf,
}

/// The most a request or response head may occupy.
const HEADER_LIMIT: usize = 64 * 1024;

/// How long a dial may take before it is a failure rather than a parked task.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// The socket file's name inside [`PROXY_DIR`], and the loopback port `socat` listens on.
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
const SANDBOX_SOCKET: &str = "egress.sock";
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
const SANDBOX_PORT: u16 = 18_080;

/// Makes a temp directory name unique without a dependency.
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// One running proxy, and the socket it is reachable at.
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
pub(in crate::sandbox::host) struct Proxy {
    host_dir: PathBuf,
    socket_host: PathBuf,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
impl Proxy {
    /// Bind the socket and start answering.
    pub(in crate::sandbox::host) fn start(net: &NetPolicy) -> Result<Self> {
        let config = Arc::new(ProxyConfig::new(net)?);
        let (host_dir, socket_host) = socket_dir()?;
        let listener = match UnixListener::bind(&socket_host) {
            Ok(listener) => listener,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&host_dir);
                return Err(Error::new(
                    ErrorKind::Unavailable,
                    format!("the bwrap egress proxy could not bind its socket: {error}"),
                )
                .at("net"));
            }
        };
        // The directory is 0700, so no other user can reach the socket; the socket's own mode keeps
        // it that way if the directory is ever replaced or its mode changed underneath us.
        if let Err(error) =
            std::fs::set_permissions(&socket_host, std::fs::Permissions::from_mode(0o600))
        {
            let _ = std::fs::remove_file(&socket_host);
            let _ = std::fs::remove_dir_all(&host_dir);
            return Err(Error::new(
                ErrorKind::Unavailable,
                format!("the bwrap egress proxy could not secure its socket: {error}"),
            )
            .at("net"));
        }
        let (stop, halted) = watch::channel(false);
        let task = tokio::spawn(accept(listener, config, halted));
        Ok(Self {
            host_dir,
            socket_host,
            stop,
            task,
        })
    }

    /// Where the sandbox reaches this proxy, once its bridge tools are known.
    pub(in crate::sandbox::host) fn endpoint(
        &self,
        socat: PathBuf,
        shell: PathBuf,
    ) -> ProxyEndpoint {
        ProxyEndpoint {
            host_dir: self.host_dir.clone(),
            socket: format!("{PROXY_DIR}/{SANDBOX_SOCKET}"),
            port: SANDBOX_PORT,
            socat,
            shell,
        }
    }

    /// The host-side socket, for a test that speaks the proxy directly.
    #[cfg(test)]
    pub(in crate::sandbox::host) fn socket_host(&self) -> &std::path::Path {
        &self.socket_host
    }

    /// Stop accepting, close every live tunnel, and remove the socket's directory.
    ///
    /// A tunnel is a task on this runtime too, and aborting the accept loop would leave it relaying
    /// after the boundary was released: the channel is what reaches it, the abort is what reaches a
    /// loop parked in `accept`. Calling this twice is harmless, which is what makes `close` and
    /// `Drop` both able to call it.
    pub(in crate::sandbox::host) fn stop(&self) {
        let _ = self.stop.send(true);
        self.task.abort();
        // The directory is the one the host made, and the socket is the only entry in it. Removing
        // the file first keeps a failed directory removal from leaving a stale socket behind.
        let _ = std::fs::remove_file(&self.socket_host);
        let _ = std::fs::remove_dir_all(&self.host_dir);
    }
}

#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The host side of the proxy, before the sandbox bridge is built.
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
fn socket_dir() -> Result<(PathBuf, PathBuf)> {
    let base = std::env::temp_dir();
    for _ in 0..64 {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let name = format!(
            "purr-kit-bwrap-{}-{stamp}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        );
        let dir = base.join(name);
        // Created at 0700 rather than created and then narrowed: a directory that exists for even a
        // moment at the umask's mode is one another local user can traverse to the socket this user
        // is about to bind. The `chmod` after it is the guarantee, because a strict umask masks the
        // mode handed to `mkdir` too.
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&dir) {
            Ok(()) => {
                // The directory is the only thing between another local user and a socket that
                // speaks for this boundary, so its mode is set rather than inherited from the
                // umask. 0700 also means only this user can traverse it to reach the socket.
                let mode = std::fs::Permissions::from_mode(0o700);
                std::fs::set_permissions(&dir, mode).map_err(|error| {
                    let _ = std::fs::remove_dir_all(&dir);
                    Error::new(
                        ErrorKind::Unavailable,
                        format!(
                            "the bwrap egress proxy could not secure its socket directory: {error}"
                        ),
                    )
                    .at("net")
                })?;
                return Ok((dir.clone(), dir.join("egress.sock")));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(Error::new(
                    ErrorKind::Unavailable,
                    format!(
                        "the bwrap egress proxy could not create its socket directory: {error}"
                    ),
                )
                .at("net"));
            }
        }
    }
    Err(Error::new(
        ErrorKind::Unavailable,
        "the bwrap egress proxy could not find an unused socket directory",
    )
    .at("net"))
}

/// What one connection may reach, and where an upstream proxy is.
pub(in crate::sandbox::host) struct ProxyConfig {
    mode: NetMode,
    upstream: Option<Upstream>,
    rules: Vec<NetRule>,
    allow: Vec<HostPattern>,
}

impl ProxyConfig {
    pub(in crate::sandbox::host) fn new(net: &NetPolicy) -> Result<Self> {
        match net.mode {
            NetMode::AllowList | NetMode::Proxy => {}
            _ => {
                return Err(Error::unsupported(
                    "the egress proxy only serves allow-list and proxy network modes",
                )
                .at("net.mode"));
            }
        }
        let upstream = match net.mode {
            NetMode::Proxy => {
                let url = net
                    .proxy
                    .as_deref()
                    .ok_or_else(|| Error::invalid("proxy mode needs net.proxy").at("net.proxy"))?;
                Some(parse_upstream(url)?)
            }
            _ => None,
        };
        let allow = net
            .allow_hosts
            .iter()
            .map(|entry| HostPattern::parse(entry))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            mode: net.mode,
            upstream,
            rules: net.rules.clone(),
            allow,
        })
    }

    /// Whether this destination may be reached.
    ///
    /// The ordered rules are consulted first, so a deny rule can override an allow-list entry. An
    /// allow-list entry is the fallback permit. With neither list, `AllowList` permits nothing and
    /// `Proxy` permits everything, because the upstream proxy is then the whole policy.
    fn permits(&self, host: &str, port: u16) -> bool {
        for rule in &self.rules {
            if rule_matches(rule, host, port) {
                return rule.action == NetAction::Allow;
            }
        }
        if !self.allow.is_empty() {
            return self.allow.iter().any(|entry| entry.matches(host, port));
        }
        matches!(self.mode, NetMode::Proxy)
    }
}

#[derive(Clone, Debug)]
struct Upstream {
    host: String,
    port: u16,
}

/// Parse the upstream an `http://` proxy URL names.
///
/// Only `http://` is relayed: a `socks5://` upstream needs a different client, and an `https://`
/// upstream needs TLS between this host and the proxy. Both are refused rather than misread as HTTP.
fn parse_upstream(url: &str) -> Result<Upstream> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(Error::invalid("net.proxy must be an http://host:port URL").at("net.proxy"));
    };
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(Error::unsupported(format!(
            "the bwrap egress proxy relays through an http:// upstream; {scheme}:// is not supported"
        ))
        .at("net.proxy"));
    }
    if rest.contains('@') {
        return Err(
            Error::unsupported("an upstream proxy with userinfo is not supported").at("net.proxy"),
        );
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if !path.is_empty() && path != "/" {
        return Err(Error::invalid("an upstream proxy URL cannot carry a path").at("net.proxy"));
    }
    let (host, port) = parse_authority(authority, 80).map_err(|_| {
        Error::invalid(format!(
            "the upstream proxy {url:?} has no usable host and port"
        ))
        .at("net.proxy")
    })?;
    if host.is_empty() {
        return Err(Error::invalid("the upstream proxy names no host").at("net.proxy"));
    }
    Ok(Upstream { host, port })
}

/// One entry of `NetPolicy::allow_hosts`: a suffix, an exact host, and an optional port.
struct HostPattern {
    host: String,
    port: Option<u16>,
}

impl HostPattern {
    fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.is_empty() {
            return Err(
                Error::invalid("a net.allow_hosts entry cannot be empty").at("net.allow_hosts")
            );
        }
        let (host, port) = split_host_port(text).map_err(|_| {
            Error::invalid(format!(
                "net.allow_hosts entry {text:?} is not a host or host:port"
            ))
            .at("net.allow_hosts")
        })?;
        Ok(Self { host, port })
    }

    fn matches(&self, host: &str, port: u16) -> bool {
        host_matches(&self.host, host) && self.port.is_none_or(|wanted| wanted == port)
    }
}

fn rule_matches(rule: &NetRule, host: &str, port: u16) -> bool {
    host_matches(&rule.host, host) && rule.port.is_none_or(|wanted| wanted == port)
}

/// Whether a pattern names this host.
///
/// A pattern that parses as an IP is exact; otherwise it is a suffix, so `example.com` matches
/// `www.example.com` and not `notexample.com`.
fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = normalize_host(pattern);
    let host = normalize_host(host);
    if pattern.is_empty() {
        return false;
    }
    if let Ok(ip) = pattern.parse::<IpAddr>() {
        return host
            .parse::<IpAddr>()
            .is_ok_and(|candidate| candidate == ip);
    }
    let pattern = pattern.strip_prefix("*.").unwrap_or(&pattern).to_owned();
    if host == pattern {
        return true;
    }
    host.len() > pattern.len()
        && host.ends_with(&pattern)
        && host.as_bytes()[host.len() - pattern.len() - 1] == b'.'
}

fn normalize_host(host: &str) -> String {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    host.trim_end_matches('.').to_ascii_lowercase()
}

fn split_host_port(text: &str) -> io::Result<(String, Option<u16>)> {
    if let Some(rest) = text.strip_prefix('[') {
        let Some((host, tail)) = rest.split_once(']') else {
            return Err(bad("an IPv6 literal has no closing bracket"));
        };
        if tail.is_empty() {
            return Ok((host.to_owned(), None));
        }
        let port = tail
            .strip_prefix(':')
            .ok_or_else(|| bad("an IPv6 literal may only be followed by a port"))?
            .parse::<u16>()
            .map_err(|_| bad("the port is not a number"))?;
        return Ok((host.to_owned(), Some(port)));
    }
    if let Some((host, port)) = text.rsplit_once(':')
        && !host.is_empty()
        && !host.contains(':')
        && !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
    {
        let port = port
            .parse::<u16>()
            .map_err(|_| bad("the port is not a number"))?;
        return Ok((host.to_owned(), Some(port)));
    }
    Ok((text.to_owned(), None))
}

fn parse_authority(authority: &str, default_port: u16) -> io::Result<(String, u16)> {
    let authority = authority.trim();
    // A path, query or fragment in the authority means the target was not the absolute form this
    // proxy reads; treating it as a hostname would dial a name no policy rule could have matched.
    if authority.is_empty()
        || authority.contains('@')
        || authority
            .bytes()
            .any(|byte| matches!(byte, b'/' | b'?' | b'#' | b' ' | b'\t'))
    {
        return Err(bad("the authority names no host"));
    }
    let (host, port) = split_host_port(authority)?;
    Ok((host, port.unwrap_or(default_port)))
}

/// Accept connections until the boundary is closed.
#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
async fn accept(
    listener: UnixListener,
    config: Arc<ProxyConfig>,
    mut halted: watch::Receiver<bool>,
) {
    let mut connections = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            biased;
            _ = halted.changed() => break,
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, _)) = accepted else {
            break;
        };
        // Reap here rather than in the select: a `join_next` held across the spawn below would
        // borrow the set the spawn needs.
        while connections.try_join_next().is_some() {}
        let config = Arc::clone(&config);
        let mut halted = halted.clone();
        // The same signal closes a tunnel that is already relaying, and the initial check covers a
        // stop that landed between the clone and this task being polled. The set owns the task, so
        // dropping it on the way out aborts whatever the signal did not reach yet.
        connections.spawn(async move {
            if *halted.borrow_and_update() {
                return;
            }
            tokio::select! {
                biased;
                _ = halted.changed() => {}
                _ = serve(stream, config, None) => {}
            }
        });
    }
}

pub(in crate::sandbox::host) async fn serve(
    mut client: impl AsyncRead + AsyncWrite + Unpin,
    config: Arc<ProxyConfig>,
    token: Option<Arc<str>>,
) -> io::Result<()> {
    let mut buffer = Vec::with_capacity(1024);
    let Some(end) = read_head(&mut client, &mut buffer).await? else {
        return Ok(());
    };
    let body = buffer.split_off(end);
    let request = match Request::parse(&buffer) {
        Ok(request) => request,
        Err(error) => return reply(&mut client, 400, &error.to_string()).await,
    };
    // A transport that carries a token answers only a request that proves it knows it, and the
    // check comes before the policy: an unauthorized request must learn nothing about what the
    // boundary would have permitted.
    if let Some(token) = &token
        && !carries_token(&request, token)
    {
        return reply(
            &mut client,
            401,
            "the request did not carry this boundary's token",
        )
        .await;
    }
    if request.method.eq_ignore_ascii_case("CONNECT") {
        tunnel(client, &request, body, &config).await
    } else {
        forward(client, &request, body, &config).await
    }
}

/// Whether the request proves it was given the transport's token.
///
/// A client handed `http://<token>@127.0.0.1:<port>` sends `Basic` credentials of `<token>:` with the
/// empty password, so that is the one spelling checked.
fn carries_token(request: &Request, token: &str) -> bool {
    let Some(value) = request.header("proxy-authorization") else {
        return false;
    };
    let Some((scheme, credentials)) = value.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("basic") && credentials.trim() == basic_credential(token)
}

/// The `Basic` credential a userinfo of `<token>@` expands to, base64-encoded by hand.
pub(in crate::sandbox::host) fn basic_credential(token: &str) -> String {
    base64(format!("{token}:").as_bytes())
}

/// Standard base64, for the one value this module has to encode.
///
/// A dependency for an alphabet this short would be a dependency in every build for every host.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let second = chunk.get(1).map_or(0, |byte| u32::from(*byte));
        let third = chunk.get(2).map_or(0, |byte| u32::from(*byte));
        let packed = (u32::from(chunk[0]) << 16) | (second << 8) | third;
        for index in 0..4 {
            if index <= chunk.len() {
                let shift = 18 - index * 6;
                text.push(char::from(ALPHABET[((packed >> shift) & 0x3f) as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

async fn tunnel(
    mut client: impl AsyncRead + AsyncWrite + Unpin,
    request: &Request,
    body: Vec<u8>,
    config: &ProxyConfig,
) -> io::Result<()> {
    let (host, port) = match parse_authority(&request.target, 443) {
        Ok(destination) => destination,
        Err(error) => return reply(&mut client, 400, &error.to_string()).await,
    };
    if !config.permits(&host, port) {
        return reply(
            &mut client,
            403,
            "the destination is not permitted by this boundary",
        )
        .await;
    }

    match &config.upstream {
        Some(upstream) => {
            let mut server = match dial(&upstream.host, upstream.port).await {
                Ok(server) => server,
                Err(_) => {
                    return reply(&mut client, 502, "the upstream proxy could not be reached")
                        .await;
                }
            };
            let head = format!(
                "CONNECT {} HTTP/1.1\r\nHost: {}\r\n\r\n",
                request.target, request.target
            );
            server.write_all(head.as_bytes()).await?;

            let mut response = Vec::new();
            let Some(end) = read_head(&mut server, &mut response).await? else {
                return reply(
                    &mut client,
                    502,
                    "the upstream proxy closed without a response",
                )
                .await;
            };
            let rest = response.split_off(end);
            if !status_ok(&response) {
                client.write_all(&response).await?;
                if !rest.is_empty() {
                    client.write_all(&rest).await?;
                }
                return Ok(());
            }
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?;
            if !body.is_empty() {
                server.write_all(&body).await?;
            }
            if !rest.is_empty() {
                client.write_all(&rest).await?;
            }
            relay(&mut client, server).await
        }
        None => {
            let mut server = match dial(&host, port).await {
                Ok(server) => server,
                Err(_) => {
                    return reply(&mut client, 502, "the destination could not be reached").await;
                }
            };
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?;
            if !body.is_empty() {
                server.write_all(&body).await?;
            }
            relay(&mut client, server).await
        }
    }
}

async fn forward(
    mut client: impl AsyncRead + AsyncWrite + Unpin,
    request: &Request,
    body: Vec<u8>,
    config: &ProxyConfig,
) -> io::Result<()> {
    let (host, port, path, absolute) = match destination(request) {
        Ok(destination) => destination,
        Err(error) => return reply(&mut client, 400, &error.to_string()).await,
    };
    if !config.permits(&host, port) {
        return reply(
            &mut client,
            403,
            "the destination is not permitted by this boundary",
        )
        .await;
    }

    // A body this proxy cannot bound is refused before a connection is made: the bytes after it
    // would be relayed as though they belonged to the request that was permitted.
    let declared = match declared_length(request) {
        Ok(declared) => declared,
        Err(error) => return reply(&mut client, 400, &error.to_string()).await,
    };

    let server = match &config.upstream {
        Some(upstream) => match dial(&upstream.host, upstream.port).await {
            Ok(server) => server,
            Err(_) => {
                return reply(&mut client, 502, "the upstream proxy could not be reached").await;
            }
        },
        None => match dial(&host, port).await {
            Ok(server) => server,
            Err(_) => return reply(&mut client, 502, "the destination could not be reached").await,
        },
    };

    let target = match (&config.upstream, absolute) {
        // An upstream proxy reads the absolute form this client already wrote.
        (Some(_), true) => request.target.clone(),
        // A client that wrote origin-form needs the authority put back for an upstream proxy.
        (Some(_), false) => absolute_target(&host, port, &path),
        // The origin server reads origin-form.
        (None, _) => path.clone(),
    };
    let (mut client_read, mut client_write) = tokio::io::split(client);
    let (mut server_read, mut server_write) = tokio::io::split(server);
    write_request(
        &mut server_write,
        request,
        &target,
        &authority(&host, port),
        declared,
    )
    .await?;
    // The body and the response move at the same time: a server may answer `100 Continue` before it
    // has read the body, and a client that asked for that answer sends nothing until it arrives.
    let _ = tokio::join!(
        write_body(&mut client_read, &mut server_write, body, declared),
        tokio::io::copy(&mut server_read, &mut client_write),
    );
    let _ = server_write.shutdown().await;
    Ok(())
}

/// The body length the request declares, when it declares one this proxy can bound.
///
/// A chunked body is refused rather than relayed: finding its end needs a parser, and a body whose
/// length this proxy cannot trust would leave it unable to tell the request from the bytes that
/// follow it.
fn declared_length(request: &Request) -> io::Result<Option<u64>> {
    if request.header("transfer-encoding").is_some() {
        return Err(bad(
            "a request with a Transfer-Encoding body is not forwarded: this proxy bounds a body by Content-Length",
        ));
    }
    match request.header("content-length") {
        Some(value) => value
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|_| bad("Content-Length is not a number")),
        None => Ok(None),
    }
}

/// Write the body the request declared, and stop there.
///
/// The request is the only thing this proxy checked. Bytes a client pipelines behind it, or sends
/// next on the same connection, would otherwise reach the server verbatim -- and in `Proxy` mode
/// that server is an HTTP proxy, which would dial whatever those bytes name, past every rule here.
async fn write_body(
    client: &mut (impl AsyncRead + Unpin),
    server: &mut (impl AsyncWrite + Unpin),
    body: Vec<u8>,
    declared: Option<u64>,
) -> io::Result<()> {
    let declared = declared.unwrap_or(0);
    let buffered = body
        .len()
        .min(usize::try_from(declared).unwrap_or(usize::MAX));
    if buffered > 0 {
        server.write_all(&body[..buffered]).await?;
    }
    let mut remaining = declared - buffered as u64;
    if remaining == 0 {
        return Ok(());
    }
    let mut limited = client.take(remaining);
    remaining -= tokio::io::copy(&mut limited, server).await?;
    if remaining > 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the client stopped before the body it declared arrived",
        ));
    }
    Ok(())
}

/// The destination of a forwarded request, and whether its target was absolute.
fn destination(request: &Request) -> io::Result<(String, u16, String, bool)> {
    let lower = request.target.to_ascii_lowercase();
    if lower.starts_with("http://") {
        let rest = &request.target[7..];
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        let (host, port) = parse_authority(authority, 80)?;
        return Ok((host, port, path.to_owned(), true));
    }
    if lower.starts_with("https://") {
        return Err(bad("https uses CONNECT rather than a forwarded request"));
    }
    if request.target.starts_with('/') {
        let host = request
            .header("host")
            .ok_or_else(|| bad("an origin-form request needs a Host header"))?;
        let (host, port) = parse_authority(host, 80)?;
        return Ok((host, port, request.target.clone(), false));
    }
    Err(bad(
        "the proxy understands CONNECT, absolute http:// targets, and origin-form requests with a Host header",
    ))
}

fn absolute_target(host: &str, port: u16, path: &str) -> String {
    format!("http://{}{path}", authority(host, port))
}

/// The `host[:port]` an absolute target and a rewritten `Host` header both spell.
fn authority(host: &str, port: u16) -> String {
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    if port == 80 {
        host
    } else {
        format!("{host}:{port}")
    }
}

async fn write_request(
    stream: &mut (impl AsyncWrite + Unpin),
    request: &Request,
    target: &str,
    authority: &str,
    declared: Option<u64>,
) -> io::Result<()> {
    let mut text = format!("{} {} {}\r\n", request.method, target, request.version);
    // The Host header is the authority this proxy dialled and permitted, not the one the client
    // wrote: an origin behind a shared address routes by this header, so forwarding the client's
    // would let it name one host in the target and another in the request it delivers.
    text.push_str("Host: ");
    text.push_str(authority);
    text.push_str("\r\n");
    // The client's framing headers are replaced rather than forwarded: the body written is the
    // length this proxy read, and a client that named two lengths would leave the server reading
    // one of them and the bytes that follow as a request of their own.
    if let Some(declared) = declared {
        text.push_str(&format!("Content-Length: {declared}\r\n"));
    }
    for (name, value) in &request.headers {
        if name.eq_ignore_ascii_case("host")
            || name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("connection")
            || name.eq_ignore_ascii_case("keep-alive")
        {
            continue;
        }
        text.push_str(name);
        text.push_str(": ");
        text.push_str(value);
        text.push_str("\r\n");
    }
    // One request is what this proxy answered for, so the connection ends with it.
    text.push_str("Connection: close\r\n\r\n");
    stream.write_all(text.as_bytes()).await
}

async fn relay(
    client: &mut (impl AsyncRead + AsyncWrite + Unpin),
    mut server: TcpStream,
) -> io::Result<()> {
    let _ = tokio::io::copy_bidirectional(client, &mut server).await;
    Ok(())
}

async fn dial(host: &str, port: u16) -> io::Result<TcpStream> {
    match tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect((host, port))).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "connecting to the destination took too long",
        )),
    }
}

async fn reply(
    client: &mut (impl AsyncWrite + Unpin),
    status: u16,
    message: &str,
) -> io::Result<()> {
    let reason = match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        502 => "Bad Gateway",
        _ => "Error",
    };
    let challenge = match status {
        // RFC 9110 has a proxy challenge use `407` and `Proxy-Authenticate`; the token is asked for
        // with `401` so a client that only knows about origin credentials still answers it.
        401 => "Proxy-Authenticate: Basic realm=\"purr-kit\"\r\n",
        _ => "",
    };
    let body = message.as_bytes();
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n{challenge}Content-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    client.write_all(head.as_bytes()).await?;
    client.write_all(body).await
}

async fn read_head(
    stream: &mut (impl AsyncRead + Unpin),
    buffer: &mut Vec<u8>,
) -> io::Result<Option<usize>> {
    loop {
        if let Some(end) = head_end(buffer) {
            // The terminator can land past the limit in a read that also completed the head, so the
            // limit is checked against the head itself rather than only against the bytes buffered.
            if end > HEADER_LIMIT {
                return Err(bad("the request or response head is too large"));
            }
            return Ok(Some(end));
        }
        if buffer.len() > HEADER_LIMIT {
            return Err(bad("the request or response head is too large"));
        }
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
        .or_else(|| {
            buffer
                .windows(2)
                .position(|window| window == b"\n\n")
                .map(|index| index + 2)
        })
}

fn status_ok(head: &[u8]) -> bool {
    std::str::from_utf8(head)
        .ok()
        .and_then(|text| text.lines().next())
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code))
}

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Refuse a control byte other than a tab in a header field.
///
/// The field is written to the origin verbatim, and `str::lines()` leaves a lone `\r` in place, so
/// a value carrying one would end the header line early and start another.
fn valid_header_field(text: &str) -> io::Result<()> {
    if text
        .bytes()
        .any(|byte| (byte < b' ' && byte != b'\t') || byte == 0x7f)
    {
        return Err(bad("a request header carries a control character"));
    }
    Ok(())
}

/// One request head.
struct Request {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn parse(bytes: &[u8]) -> io::Result<Self> {
        let text = std::str::from_utf8(bytes).map_err(|_| bad("the request head is not UTF-8"))?;
        let mut lines = text.lines();
        let first = lines
            .next()
            .ok_or_else(|| bad("the request has no request line"))?;
        let mut parts = first.split_whitespace();
        let method = parts
            .next()
            .ok_or_else(|| bad("the request line has no method"))?
            .to_owned();
        let target = parts
            .next()
            .ok_or_else(|| bad("the request line has no target"))?
            .to_owned();
        let version = parts
            .next()
            .ok_or_else(|| bad("the request line has no version"))?
            .to_owned();
        if parts.next().is_some() {
            return Err(bad("the request line has too many parts"));
        }
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                break;
            }
            let (name, value) = line
                .split_once(':')
                .ok_or_else(|| bad("a request header has no colon"))?;
            let (name, value) = (name.trim(), value.trim());
            // The pair is written to the origin verbatim, so a control byte in either half would
            // let the client shape the request the origin reads.
            valid_header_field(name)?;
            valid_header_field(value)?;
            headers.push((name.to_owned(), value.to_owned()));
        }
        Ok(Self {
            method,
            target,
            version,
            headers,
        })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test asserts, so a panic is how it reports the failure"
    )]

    use std::time::Duration;

    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    use super::*;
    use tokio::net::UnixStream;

    fn policy(
        mode: NetMode,
        allow_hosts: &[&str],
        rules: Vec<NetRule>,
        proxy: Option<&str>,
    ) -> NetPolicy {
        NetPolicy {
            mode,
            allow_hosts: allow_hosts
                .iter()
                .map(|entry| (*entry).to_owned())
                .collect(),
            rules,
            proxy: proxy.map(str::to_owned),
            ..NetPolicy::default()
        }
    }

    fn deny(host: &str) -> NetRule {
        NetRule {
            action: NetAction::Deny,
            host: host.to_owned(),
            port: None,
            reason: None,
        }
    }

    #[test]
    fn a_deny_rule_beats_a_later_allow() {
        let config = ProxyConfig::new(&policy(
            NetMode::AllowList,
            &["example.com"],
            vec![deny("evil.example.com")],
            None,
        ))
        .unwrap();

        assert!(config.permits("example.com", 443));
        assert!(!config.permits("evil.example.com", 443), "rules come first");
    }

    #[test]
    fn an_allow_list_denies_what_it_does_not_name() {
        let config = ProxyConfig::new(&policy(
            NetMode::AllowList,
            &["example.com:443"],
            vec![],
            None,
        ))
        .unwrap();

        assert!(config.permits("example.com", 443));
        assert!(config.permits("api.example.com", 443), "a suffix matches");
        assert!(
            !config.permits("notexample.com", 443),
            "a suffix stops at a label"
        );
        assert!(
            !config.permits("example.com", 80),
            "the port is a condition"
        );
        assert!(!config.permits("other.test", 443));
    }

    #[test]
    fn an_exact_ip_is_not_a_suffix() {
        let config =
            ProxyConfig::new(&policy(NetMode::AllowList, &["10.0.0.1"], vec![], None)).unwrap();

        assert!(config.permits("10.0.0.1", 443));
        assert!(!config.permits("110.0.0.1", 443));
        assert!(!config.permits("10.0.0.10", 443));
    }

    #[test]
    fn a_proxy_without_a_list_allows_every_destination() {
        let config = ProxyConfig::new(&policy(
            NetMode::Proxy,
            &[],
            Vec::new(),
            Some("http://127.0.0.1:3128"),
        ))
        .unwrap();

        assert!(config.permits("anything.test", 443));
    }

    #[test]
    fn a_proxy_with_a_list_denies_what_the_list_does_not_name() {
        let config = ProxyConfig::new(&policy(
            NetMode::Proxy,
            &["example.com"],
            Vec::new(),
            Some("http://127.0.0.1:3128"),
        ))
        .unwrap();

        assert!(config.permits("example.com", 443));
        assert!(!config.permits("other.test", 443));
    }

    #[test]
    fn an_upstream_must_speak_http() {
        let error = parse_upstream("socks5://127.0.0.1:1080").unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
        assert_eq!(error.field.as_deref(), Some("net.proxy"));

        let error = parse_upstream("https://proxy.example").unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");

        let upstream = parse_upstream("http://proxy.example:3128").unwrap();
        assert_eq!(upstream.host, "proxy.example");
        assert_eq!(upstream.port, 3128);
    }

    #[test]
    fn a_duplicate_header_is_ignored_after_the_first() {
        let request = Request::parse(
            b"GET http://example.com/ HTTP/1.1\r\nHost: first\r\nHost: second\r\n\r\n",
        )
        .unwrap();
        assert_eq!(request.header("host"), Some("first"));
    }

    #[test]
    fn a_basic_credential_is_the_token_and_an_empty_password() {
        // The vector is RFC 4648's, so the encoder is pinned by something other than itself.
        assert_eq!(basic_credential("abc"), "YWJjOg==");
        assert_eq!(basic_credential("ab"), "YWI6");
    }

    async fn serve_with_token(
        token: &str,
    ) -> (
        tokio::net::UnixStream,
        tokio::task::JoinHandle<io::Result<()>>,
    ) {
        let config = Arc::new(
            ProxyConfig::new(&policy(
                NetMode::AllowList,
                &["example.com"],
                Vec::new(),
                None,
            ))
            .unwrap(),
        );
        let (server, client) = UnixStream::pair().unwrap();
        let token: Arc<str> = Arc::from(token);
        let task = tokio::spawn(serve(server, config, Some(token)));
        (client, task)
    }

    #[tokio::test]
    async fn a_transport_with_a_token_refuses_a_request_without_one() {
        let (mut client, task) = serve_with_token("0123456789abcdef0123456789abcdef").await;
        client
            .write_all(b"GET http://other.test/ HTTP/1.1\r\nHost: other.test\r\n\r\n")
            .await
            .unwrap();
        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(b"HTTP/1.1 401 "),
            "an unauthorized request must be refused before the policy answers: {}",
            String::from_utf8_lossy(&response)
        );
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_transport_with_a_token_passes_a_request_that_carries_it_to_the_policy() {
        let (mut client, task) = serve_with_token("0123456789abcdef0123456789abcdef").await;
        let credential = basic_credential("0123456789abcdef0123456789abcdef");
        let head = format!(
            "GET http://other.test/ HTTP/1.1\r\nHost: other.test\r\nProxy-Authorization: Basic {credential}\r\n\r\n"
        );
        client.write_all(head.as_bytes()).await.unwrap();
        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(b"HTTP/1.1 403 "),
            "with the token the policy decides, and it denies this host: {}",
            String::from_utf8_lossy(&response)
        );
        task.await.unwrap().unwrap();
    }

    async fn read_until(stream: &mut (impl AsyncRead + Unpin), marker: &[u8]) -> Vec<u8> {
        let mut buffer = Vec::new();
        loop {
            if buffer.windows(marker.len()).any(|window| window == marker) {
                return buffer;
            }
            let mut chunk = [0u8; 1024];
            let read = timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .unwrap()
                .unwrap();
            if read == 0 {
                return buffer;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    async fn echo_server() -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 64];
            loop {
                let read = stream.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                stream.write_all(&buffer[..read]).await.unwrap();
            }
        });
        (port, task)
    }

    #[tokio::test]
    async fn an_allow_list_tunnels_a_permitted_connect() {
        let (port, server) = echo_server().await;
        let proxy = Proxy::start(&policy(
            NetMode::AllowList,
            &[&format!("127.0.0.1:{port}")],
            Vec::new(),
            None,
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(
                format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();

        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );

        client.write_all(b"ping").await.unwrap();
        let mut echoed = [0u8; 4];
        timeout(Duration::from_secs(5), client.read_exact(&mut echoed))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&echoed, b"ping");
        server.abort();
    }

    #[tokio::test]
    async fn an_allow_list_refuses_a_connect_it_did_not_name() {
        let proxy = Proxy::start(&policy(
            NetMode::AllowList,
            &["example.com"],
            Vec::new(),
            None,
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(b"CONNECT 127.0.0.1:9 HTTP/1.1\r\nHost: 127.0.0.1:9\r\n\r\n")
            .await
            .unwrap();

        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(b"HTTP/1.1 403"),
            "{}",
            String::from_utf8_lossy(&response)
        );
    }

    #[tokio::test]
    async fn a_proxy_relays_a_connect_through_its_upstream() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = listener.local_addr().unwrap().port();
        let upstream = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let head = read_until(&mut stream, b"\r\n\r\n").await;
            assert!(
                head.starts_with(b"CONNECT 127.0.0.1:443"),
                "{}",
                String::from_utf8_lossy(&head)
            );
            stream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut buffer = [0u8; 64];
            let read = stream.read(&mut buffer).await.unwrap();
            stream.write_all(&buffer[..read]).await.unwrap();
        });

        let proxy = Proxy::start(&policy(
            NetMode::Proxy,
            &[],
            Vec::new(),
            Some(&format!("http://127.0.0.1:{upstream_port}")),
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(b"CONNECT 127.0.0.1:443 HTTP/1.1\r\nHost: 127.0.0.1:443\r\n\r\n")
            .await
            .unwrap();
        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );

        client.write_all(b"ping").await.unwrap();
        let mut echoed = [0u8; 4];
        timeout(Duration::from_secs(5), client.read_exact(&mut echoed))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&echoed, b"ping");
        upstream.await.unwrap();
    }

    #[tokio::test]
    async fn an_allow_list_rewrites_a_forward_request_for_its_origin() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let head = read_until(&mut stream, b"\r\n\r\n").await;
            assert!(
                head.starts_with(b"GET /path HTTP/1.1"),
                "{}",
                String::from_utf8_lossy(&head)
            );
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
        });

        let proxy = Proxy::start(&policy(
            NetMode::AllowList,
            &[&format!("127.0.0.1:{port}")],
            Vec::new(),
            None,
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(
                format!(
                    "GET http://127.0.0.1:{port}/path HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();

        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        origin.await.unwrap();
    }

    #[tokio::test]
    async fn a_forwarded_request_carries_the_host_it_was_dialled_for() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let head = read_until(&mut stream, b"\r\n\r\n").await;
            let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
            assert!(
                head.contains(&format!("host: 127.0.0.1:{port}")),
                "the dialled authority is the Host header: {head}"
            );
            assert!(
                !head.contains("internal.test"),
                "a client cannot name one host in the target and another in Host: {head}"
            );
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });

        let proxy = Proxy::start(&policy(
            NetMode::AllowList,
            &[&format!("127.0.0.1:{port}")],
            Vec::new(),
            None,
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(
                format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: internal.test\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        origin.await.unwrap();
    }

    #[test]
    fn an_authority_with_a_path_or_query_is_refused() {
        for authority in ["example.com/path", "example.com?x", "example.com#x"] {
            assert!(
                parse_authority(authority, 80).is_err(),
                "{authority} is not a host and a port"
            );
        }
    }

    #[tokio::test]
    async fn a_request_pipelined_behind_the_first_never_reaches_the_server() {
        // An upstream proxy honours the target each request names, so relaying the bytes behind the
        // first request would let a client reach a destination no rule in this boundary permitted.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = listener.local_addr().unwrap().port();
        let (report, mut reported) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
        let upstream = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // The head read can carry the first bytes behind it, so what it kept past the head is
            // part of what the proxy forwarded.
            let received = read_until(&mut stream, b"\r\n\r\n").await;
            let end = head_end(&received).unwrap();
            let head = String::from_utf8_lossy(&received[..end]).to_ascii_lowercase();
            assert!(head.starts_with("get http://allowed.test/a"), "{head}");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
            let mut after = received[end..].to_vec();
            let mut chunk = [0u8; 256];
            while let Ok(Ok(read)) =
                timeout(Duration::from_millis(300), stream.read(&mut chunk)).await
            {
                if read == 0 {
                    break;
                }
                after.extend_from_slice(&chunk[..read]);
            }
            let _ = report.send(after).await;
        });

        let proxy = Proxy::start(&policy(
            NetMode::Proxy,
            &[],
            Vec::new(),
            Some(&format!("http://127.0.0.1:{upstream_port}")),
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(
                b"GET http://allowed.test/a HTTP/1.1\r\nHost: allowed.test\r\n\r\n\
                  GET http://blocked.test/b HTTP/1.1\r\nHost: blocked.test\r\n\r\n",
            )
            .await
            .unwrap();

        let response = read_until(&mut client, b"ok").await;
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        let after = reported.recv().await.unwrap();
        assert!(
            after.is_empty(),
            "the second request was relayed: {}",
            String::from_utf8_lossy(&after)
        );
        upstream.await.unwrap();
    }

    #[tokio::test]
    async fn a_body_is_bounded_by_the_length_the_request_declared() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (report, mut reported) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
        let origin = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let mut chunk = [0u8; 64];
            let end = loop {
                if let Some(end) = head_end(&received) {
                    break end;
                }
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "the proxy closed before it wrote the request");
                received.extend_from_slice(&chunk[..read]);
            };
            let head = String::from_utf8_lossy(&received[..end]).to_ascii_lowercase();
            assert!(head.contains("connection: close"), "{head}");
            assert!(!head.contains("keep-alive"), "{head}");
            assert_eq!(head.matches("content-length: 3").count(), 1, "{head}");
            while received.len() < end + 3 {
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "the proxy closed before it wrote the body");
                received.extend_from_slice(&chunk[..read]);
            }
            let _ = report.send(received[end..end + 3].to_vec()).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
        });

        let proxy = Proxy::start(&policy(
            NetMode::AllowList,
            &[&format!("127.0.0.1:{port}")],
            Vec::new(),
            None,
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(
                format!(
                    "POST http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     Content-Length: 3\r\nConnection: keep-alive\r\n\r\nabc\
                     GET http://blocked.test/ HTTP/1.1\r\nHost: blocked.test\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();

        let response = read_until(&mut client, b"ok").await;
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        assert_eq!(reported.recv().await.unwrap(), b"abc");
        origin.await.unwrap();
    }

    #[tokio::test]
    async fn a_chunked_request_is_refused_rather_than_relayed() {
        let proxy = Proxy::start(&policy(
            NetMode::AllowList,
            &["127.0.0.1"],
            Vec::new(),
            None,
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(
                b"POST http://127.0.0.1:9/ HTTP/1.1\r\nHost: 127.0.0.1:9\r\n\
                  Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            )
            .await
            .unwrap();

        // 400 rather than 502: the request was refused for its framing, before anything was dialled.
        let response = read_until(&mut client, b"\r\n\r\n").await;
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(response.contains("Transfer-Encoding"), "{response}");
    }

    #[tokio::test]
    async fn a_header_with_a_bare_carriage_return_is_refused() {
        let proxy = Proxy::start(&policy(
            NetMode::AllowList,
            &["127.0.0.1"],
            Vec::new(),
            None,
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(
                b"GET http://127.0.0.1:9/ HTTP/1.1\r\nHost: 127.0.0.1:9\r\n\
                  X-Split: left\rright\r\n\r\n",
            )
            .await
            .unwrap();

        // A lone `\r` survives `str::lines()`, and written back verbatim it would start a header
        // line of the client's choosing inside the origin's request.
        let response = read_until(&mut client, b"\r\n\r\n").await;
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(response.contains("control character"), "{response}");
    }

    #[tokio::test]
    async fn a_head_that_ends_past_the_limit_is_refused() {
        let mut bytes = vec![b'a'; HEADER_LIMIT + 8];
        bytes.extend_from_slice(b"\r\n\r\n");
        let mut input: &[u8] = &bytes;
        let mut buffer = Vec::new();

        let error = read_head(&mut input, &mut buffer).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn the_socket_directory_is_reachable_only_by_this_user() {
        let (dir, socket) = socket_dir().unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "another user must not reach the proxy socket");
        assert_eq!(socket, dir.join("egress.sock"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn the_proxy_socket_is_reachable_only_by_this_user() {
        let proxy = Proxy::start(&policy(NetMode::AllowList, &[], Vec::new(), None)).unwrap();
        let mode = std::fs::metadata(proxy.socket_host())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o600,
            "another user must not speak through the socket"
        );
    }

    #[tokio::test]
    async fn stopping_the_proxy_closes_a_live_tunnel() {
        let (port, server) = echo_server().await;
        let proxy = Proxy::start(&policy(
            NetMode::AllowList,
            &[&format!("127.0.0.1:{port}")],
            Vec::new(),
            None,
        ))
        .unwrap();
        let mut client = UnixStream::connect(proxy.socket_host()).await.unwrap();
        client
            .write_all(
                format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&response)
        );
        client.write_all(b"ping").await.unwrap();
        let mut echoed = [0u8; 4];
        timeout(Duration::from_secs(5), client.read_exact(&mut echoed))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&echoed, b"ping");

        proxy.stop();

        // The tunnel was relaying and is now closed, so the next read is an end of stream rather
        // than another byte forwarded after the boundary was released.
        let mut byte = [0u8; 1];
        match timeout(Duration::from_secs(5), client.read(&mut byte))
            .await
            .unwrap()
        {
            Ok(0) => {}
            Ok(read) => panic!("a stopped proxy relayed {read} byte(s)"),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::ConnectionReset),
        }
        server.abort();
    }
}
