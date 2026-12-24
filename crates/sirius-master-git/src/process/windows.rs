//! Containment by a Job Object, which replaces the Unix process group.
use super::Error;
use tokio::process::{Child, Command};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
    System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
};

/// The child starts suspended, see [`Tree`]. Without an askpass program and with terminal prompts
/// disabled, Git fails instead of asking; SSH_ASKPASS is Git's remaining fallback.
pub(super) fn prepare(command: &mut Command) {
    command
        .env("GIT_CONFIG_GLOBAL", "NUL")
        .env_remove("SSH_ASKPASS")
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
}

/// Owns the Git process and every helper it starts. Dropping an armed tree kills them all.
///
/// The child starts suspended and runs only after assignment, so no helper can escape before
/// containment. Kill-on-close also covers this process exiting abnormally while Git is running.
pub(super) struct Tree {
    job: HANDLE,
    armed: bool,
}
// SAFETY: the handle is owned exclusively and only used through thread-safe kernel calls.
unsafe impl Send for Tree {}
impl Tree {
    pub(super) fn contain(child: &Child) -> Result<Self, Error> {
        let process = child.raw_handle().ok_or(Error::Spawn)?;
        let pid = child.id().ok_or(Error::Spawn)?;
        // SAFETY: plain kernel object calls on handles this function owns or borrows
        // from the live child; failure paths close the job, which kills the child.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(Error::Spawn);
            }
            let tree = Self { job, armed: true };
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if tree.limit(&limits) == 0 || AssignProcessToJobObject(job, process as _) == 0 {
                return Err(Error::Spawn);
            }
            resume(pid)?;
            Ok(tree)
        }
    }
    unsafe fn limit(&self, limits: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION) -> i32 {
        SetInformationJobObject(
            self.job,
            JobObjectExtendedLimitInformation,
            limits as *const _ as *const _,
            std::mem::size_of_val(limits) as u32,
        )
    }
    /// Lets a helper that outlives a successful command live on, for example a signing agent.
    pub(super) fn release(mut self) {
        self.armed = false;
    }
}
/// Resume the single initial thread of a process created with CREATE_SUSPENDED.
fn resume(pid: u32) -> Result<(), Error> {
    // SAFETY: the snapshot and thread handles are closed before returning.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(Error::Spawn);
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut resumed = 0;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    if ResumeThread(thread) != u32::MAX {
                        resumed += 1;
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        if resumed == 0 {
            Err(Error::Spawn)
        } else {
            Ok(())
        }
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: the job handle is owned and closed exactly once here.
        unsafe {
            if self.armed {
                TerminateJobObject(self.job, 1);
            } else {
                // Match Unix success semantics: a helper that outlives a successful
                // command (for example a signing agent) is not killed by closing the job.
                let limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                self.limit(&limits);
            }
            CloseHandle(self.job);
        }
    }
}
