//! Windows Job Object process-tree containment, `CREATE_SUSPENDED` hand-off and
//! process liveness diagnostics.
//!
//! # Why a Job Object
//!
//! The engine is a child process that may spawn further children (codec helpers,
//! probe processes, …). Killing our direct child is not enough: on a crash, a restart,
//! an application drop or a forced stop, **every** process of that tree must die.
//! Windows Job Objects with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` are the only primitive
//! that guarantees this: when the last handle to the job closes, the kernel terminates
//! every process still assigned to it, including grandchildren, recursively.
//!
//! # Race-free assignment
//!
//! Assigning a *running* child to the job leaves a window in which the child (or a
//! child it spawns) could escape the job. The supervisor therefore creates the child
//! with `CREATE_SUSPENDED`, assigns the suspended process to the job (the process has
//! exactly one thread and cannot execute any instruction, so it cannot spawn
//! anything), and only then resumes its primary thread. See
//! [`resume_primary_thread`].
//!
//! # Fail closed
//!
//! If the job object cannot be created or configured, or the suspended child cannot be
//! assigned/resumed, the supervisor refuses to run the engine at all rather than run a
//! sidecar it cannot clean up. There is no "run without containment" fallback.
//!
//! # Non-Windows
//!
//! Process-tree containment is only implemented for Windows here (the C05 acceptance
//! target). On other platforms every operation returns [`JobError::Unsupported`] and
//! the supervisor refuses to start, instead of silently leaking a process tree.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::size_of;

/// A failure of process-tree containment. Contains only OS error codes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum JobError {
    /// `CreateJobObjectW` failed with this Win32 error code.
    #[error("CreateJobObjectW failed (os error {0})")]
    Create(u32),
    /// `SetInformationJobObject` failed with this Win32 error code.
    #[error("SetInformationJobObject failed (os error {0})")]
    Configure(u32),
    /// `AssignProcessToJobObject` failed with this Win32 error code.
    #[error("AssignProcessToJobObject failed (os error {0})")]
    Assign(u32),
    /// `TerminateJobObject` failed with this Win32 error code.
    #[error("TerminateJobObject failed (os error {0})")]
    Terminate(u32),
    /// The thread snapshot could not be created (Win32 error code).
    #[error("thread snapshot failed (os error {0})")]
    Snapshot(u32),
    /// The suspended child had no discoverable primary thread.
    #[error("suspended child has no primary thread")]
    NoPrimaryThread,
    /// `OpenThread` failed with this Win32 error code.
    #[error("OpenThread failed (os error {0})")]
    OpenThread(u32),
    /// `ResumeThread` failed with this Win32 error code.
    #[error("ResumeThread failed (os error {0})")]
    Resume(u32),
    /// Process-tree containment is not implemented on this platform.
    #[error("process-tree containment is unsupported on this platform")]
    Unsupported,
}

#[cfg(windows)]
mod windows_impl {
    use super::{JobError, c_void, size_of};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION,
        ResumeThread, THREAD_SUSPEND_RESUME,
    };

    /// `STILL_ACTIVE` exit code reported by `GetExitCodeProcess` for a live process.
    const STILL_ACTIVE: u32 = 259;

    /// Owned handle to a Job Object configured to kill its members on close.
    #[derive(Debug)]
    pub struct JobHandle {
        handle: HANDLE,
    }

    // SAFETY: a kernel job-object handle is a process-wide numeric handle that may be
    // used from any thread; the Win32 API is thread-safe for these operations and the
    // handle is closed exactly once (in `Drop`) after the last `Arc` reference ends.
    unsafe impl Send for JobHandle {}
    // SAFETY: see above; `TerminateJobObject`/`CloseHandle` are thread-safe.
    unsafe impl Sync for JobHandle {}

    impl JobHandle {
        /// Creates a job object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
        ///
        /// The handle is intentionally not inheritable, so the child cannot close (and
        /// thereby kill) the tree from the inside.
        pub fn create() -> Result<Self, JobError> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle == 0 {
                return Err(JobError::Create(last_error()));
            }
            let job = Self { handle };
            // SAFETY: `info` is fully initialised below and its size is passed exactly.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const c_void,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                let code = last_error();
                // `job` is dropped here, which closes the handle (and kills nothing,
                // since no process was assigned yet).
                return Err(JobError::Configure(code));
            }
            Ok(job)
        }

        /// Assigns a process to the job. Must be called on a suspended child.
        pub fn assign(&self, process: HANDLE) -> Result<(), JobError> {
            let ok = unsafe { AssignProcessToJobObject(self.handle, process) };
            if ok == 0 {
                return Err(JobError::Assign(last_error()));
            }
            Ok(())
        }

        /// Terminates every process in the job. Idempotent; errors are best effort.
        pub fn terminate(&self) -> Result<(), JobError> {
            let ok = unsafe { TerminateJobObject(self.handle, 1) };
            if ok == 0 {
                return Err(JobError::Terminate(last_error()));
            }
            Ok(())
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            // `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: closing the last job handle kills
            // every remaining process of the tree, even on a panicking drop.
            unsafe { CloseHandle(self.handle) };
        }
    }

    fn last_error() -> u32 {
        unsafe { GetLastError() }
    }

    /// Resumes the single primary thread of a process created with `CREATE_SUSPENDED`.
    ///
    /// A `CREATE_SUSPENDED` process has exactly one thread (the primary thread, suspend
    /// count 1) and cannot create more until it runs, so finding the thread owned by
    /// `pid` in a snapshot is unambiguous. This is what makes the job assignment
    /// race-free: no user code of the child runs before it is inside the job.
    pub fn resume_primary_thread(pid: u32) -> Result<(), JobError> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(JobError::Snapshot(last_error()));
        }
        // SAFETY: `entry` is zero-initialised and `dwSize` is set as the API requires.
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut primary_thread: Option<u32> = None;
        let mut ok = unsafe { Thread32First(snapshot, &mut entry) };
        while ok != 0 {
            if entry.th32OwnerProcessID == pid {
                primary_thread = Some(entry.th32ThreadID);
                break;
            }
            ok = unsafe { Thread32Next(snapshot, &mut entry) };
        }
        unsafe { CloseHandle(snapshot) };

        let thread_id = primary_thread.ok_or(JobError::NoPrimaryThread)?;
        // `binherithandle` = 0: the child must not inherit our thread handle.
        let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, thread_id) };
        if thread == 0 {
            return Err(JobError::OpenThread(last_error()));
        }
        let previous_count = unsafe { ResumeThread(thread) };
        unsafe { CloseHandle(thread) };
        if previous_count == u32::MAX {
            return Err(JobError::Resume(last_error()));
        }
        // A well-formed CREATE_SUSPENDED child reports exactly one pending suspension.
        if previous_count != 1 {
            return Err(JobError::Resume(previous_count));
        }
        Ok(())
    }

    /// Best-effort liveness probe for diagnostics and tests.
    ///
    /// Returns `false` when the process does not exist, has exited, or cannot be
    /// opened. PID reuse within the probe window is theoretically possible; callers
    /// that need certainty hold the process handle instead.
    pub fn process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle == 0 {
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        unsafe { CloseHandle(handle) };
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

#[cfg(windows)]
pub use windows_impl::{JobHandle, process_alive, resume_primary_thread};

#[cfg(windows)]
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

/// Creation flags for the engine child: suspended (job assignment happens while it
/// cannot run) and without a console window.
#[cfg(windows)]
pub const CHILD_CREATION_FLAGS: u32 = CREATE_SUSPENDED | CREATE_NO_WINDOW;

#[cfg(not(windows))]
pub use job_stub::{JobHandle, process_alive, resume_primary_thread};

/// Creation flags are all zero on platforms without the suspended-job hand-off.
#[cfg(not(windows))]
pub const CHILD_CREATION_FLAGS: u32 = 0;

/// Stub containment for non-Windows platforms: refuses to run an unsupervised tree.
#[cfg(not(windows))]
mod job_stub {
    use super::JobError;

    /// A placeholder that can never be created on this platform.
    #[derive(Debug)]
    pub struct JobHandle;

    impl JobHandle {
        /// Always fails: no containment primitive is implemented for this platform.
        pub fn create() -> Result<Self, JobError> {
            Err(JobError::Unsupported)
        }

        /// Always fails.
        pub fn assign(&self, _process: isize) -> Result<(), JobError> {
            Err(JobError::Unsupported)
        }

        /// No-op.
        pub fn terminate(&self) -> Result<(), JobError> {
            Err(JobError::Unsupported)
        }
    }

    /// Never resumes anything on this platform.
    pub fn resume_primary_thread(_pid: u32) -> Result<(), JobError> {
        Err(JobError::Unsupported)
    }

    /// Liveness cannot be probed without a platform primitive.
    pub fn process_alive(_pid: u32) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn job_handle_creation_terminates_nothing_and_closes_cleanly() {
        use super::JobHandle;
        let job = JobHandle::create().expect("job object");
        // Terminating an empty job is allowed and must not panic.
        let _ = job.terminate();
        drop(job);
    }

    #[cfg(windows)]
    #[test]
    fn current_process_is_alive_and_bogus_pid_is_not() {
        use super::process_alive;
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(0));
        // A pid that is very unlikely to exist (and would fail to open anyway).
        assert!(!process_alive(u32::MAX));
    }
}
