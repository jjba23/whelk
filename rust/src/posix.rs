// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The small POSIX boundary the shell needs.
//!
//! Keeping these calls here gives the rest of the crate a safe, documented
//! boundary instead of repeating `sigaction` setup in every process that
//! installs a handler.  The handlers themselves stay `extern "C"`: they are
//! called by the kernel, not by Rust.

use std::io;
use std::process::Command;

/// The signals a terminal, service manager or logout sends a desktop process.
pub(crate) const TERMINATION_SIGNALS: [libc::c_int; 3] =
    [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// Install `handler` for every signal in `signals`.
///
/// No `SA_RESTART` is requested: a blocking wait must wake up and see the
/// `AtomicBool` the handler sets, rather than resume as if nothing happened.
pub(crate) fn install_signal_handler(
    handler: extern "C" fn(libc::c_int),
    signals: &[libc::c_int],
) -> io::Result<()> {
    // SAFETY: `sigaction` is a plain C struct for which all-zero is a valid
    // initial value; every field used below is assigned before `sigaction` is
    // called.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };

    action.sa_sigaction = handler as *const () as usize;
    action.sa_flags = 0;

    // SAFETY: `action.sa_mask` points to the initialized signal set inside
    // `action`, and `sigemptyset` initializes it in place.
    if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0 {
        return Err(io::Error::last_os_error());
    }

    for &signal in signals {
        // SAFETY: `action` is fully initialized above and remains alive for
        // the call; the old-action pointer is deliberately null.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }

    Ok(())
}

/// Send `signal` to `pid`, ignoring a process that has already exited.
///
/// This is used from a signal handler, so it deliberately does not allocate or
/// build an `io::Error`; the caller has no useful recovery path anyway.
pub(crate) fn signal_process(pid: libc::pid_t, signal: libc::c_int) {
    // SAFETY: `kill` takes a pid and a signal number and has no pointer
    // arguments.  It is async-signal-safe.
    unsafe {
        libc::kill(pid, signal);
    }
}

/// This process's identifier.  `getpid` cannot fail.
pub(crate) fn process_id() -> libc::pid_t {
    // SAFETY: `getpid` has no arguments and cannot fail.
    unsafe { libc::getpid() }
}

/// The real uid of the user this process runs as.
///
/// A shell started from a session manager runs as the session's user, so this is
/// the uid the bus compares a connecting peer against.
pub(crate) fn user_id() -> u32 {
    // SAFETY: `getuid` has no arguments and cannot fail.
    unsafe { libc::getuid() }
}

/// The uid of the process on the other end of `stream`.
///
/// On Linux the kernel reports it through `SO_PEERCRED`; the credentials are
/// those captured when the connection was made, so a peer cannot change them
/// afterwards.  `None` means the kernel would not answer, which the bus treats
/// as a refusal rather than as a permission.
#[cfg(target_os = "linux")]
pub(crate) fn peer_uid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;

    // SAFETY: `SO_PEERCRED` fills a `struct ucred` of exactly this size.  The
    // length is initialized to the size of the value the kernel writes, and the
    // descriptor stays open for the duration of the call.
    unsafe {
        let mut credentials: libc::ucred = std::mem::zeroed();
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let status = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut credentials as *mut libc::ucred as *mut libc::c_void,
            &mut length,
        );

        if status != 0 || length as usize != std::mem::size_of::<libc::ucred>() {
            return None;
        }

        Some(credentials.uid)
    }
}

/// The uid of the process on the other end of `stream`.
///
/// A platform without `SO_PEERCRED` cannot prove who connected, so the answer
/// is `None` and the bus refuses the connection: the socket's directory mode is
/// the only remaining guarantee, and guessing is worse than a clear failure.
#[cfg(not(target_os = "linux"))]
pub(crate) fn peer_uid(_stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    None
}

/// Ask Linux to terminate `command` when this process exits.
///
/// The watcher is a child, but the lock screens it starts are not: a shell
/// restart must not leave a second watcher behind, and a running lock screen
/// must outlive the shell that asked for it.
pub(crate) fn die_with_parent(command: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;

        // SAFETY: the closure runs after `fork' in the child.  `prctl' is
        // async-signal-safe and the closure touches no Rust state or heap.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                    return Err(io::Error::last_os_error());
                }

                Ok(())
            });
        }
    }

    #[cfg(not(target_os = "linux"))]
    let _ = command;
}
