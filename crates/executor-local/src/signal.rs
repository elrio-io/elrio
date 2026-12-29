//! Process-group signalling.

use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;

/// Sends `sig` to the process group `pgid`. A group that no longer exists is
/// not an error.
pub(crate) fn signal_group(pgid: u32, sig: Signal) {
    let Ok(pgid) = i32::try_from(pgid) else {
        return;
    };
    match killpg(Pid::from_raw(pgid), sig) {
        Ok(()) | Err(Errno::ESRCH) => {}
        Err(e) => tracing::warn!(pgid, ?sig, error = %e, "killpg failed"),
    }
}
