//! Containment by a process group.
use super::Error;
use tokio::process::{Child, Command};

/// Gives the child a process group of its own, and no configuration or password program of the user.
pub(super) fn prepare(command: &mut Command) {
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .process_group(0);
}

/// Owns the Git process and every helper it starts. Dropping an armed tree kills them all.
pub(super) struct Tree {
    id: u32,
    armed: bool,
}
impl Tree {
    pub(super) fn contain(child: &Child) -> Result<Self, Error> {
        Ok(Self {
            id: child.id().ok_or(Error::Spawn)?,
            armed: true,
        })
    }
    /// Lets a helper that outlives a successful command live on, for example a signing agent.
    pub(super) fn release(mut self) {
        self.armed = false;
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: the child was placed in its own process group before exec.
            // Negative PID targets only that group's Git/helper descendants.
            unsafe {
                libc::kill(-(self.id as i32), libc::SIGKILL);
            }
        }
    }
}
