//! Implementations of [`Backend`](crate::sandbox::Backend) that bind a platform.
//!
//! A driver binds a vendor over a network; a host binds an operating system. That is why the code
//! sits in a directory of its own: this is where a kernel mechanism is named, and where a crate that
//! arrives behind a feature is allowed, because a platform's interface is not the core's.
//!
//! One host ships: [`local`], which starts a real process and confines nothing. It is not a sandbox
//! and does not pretend to be one — every boundary it cannot keep is reported as `false`, so
//! `Sandbox::open` refuses a confinement rather than running without it. It needs no crate, and
//! therefore no feature: a build that enables nothing else can still run a command.
//!
//! What every host that confines by wrapping a command shares — the spawn, the pipes, the log by
//! cursor, the exit and the manager's lifecycle — sits in `supervisor` beside it, so a second host
//! supplies its claims and its wrapped argv rather than another copy of the process plumbing.

pub mod local;
mod supervisor;
