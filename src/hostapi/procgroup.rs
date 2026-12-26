//! A child process together with everything it starts, so that a timeout can
//! stop all of it. A process group on Unix, a job object on Windows.

use std::process::{Child, Command};

pub(super) use imp::ProcGroup;

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::sync::Once;
    use std::sync::atomic::{AtomicI32, Ordering};

    /// The groups that are alive now, for [`forward`]. 0 is a free slot. A
    /// signal handler may not lock or allocate, hence a fixed array. A group
    /// that finds no free slot still works, it only misses forwarded signals.
    static ACTIVE: [AtomicI32; 256] = [const { AtomicI32::new(0) }; 256];

    /// What a terminal sends to its foreground process group: Ctrl-C, Ctrl-\
    /// and the loss of the terminal.
    const TERMINAL_SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP];

    /// A group of its own takes the child out of the terminal's foreground
    /// group, so Ctrl-C would stop config-weave and leave the child running.
    /// Pass the signal on to each group, then die from it as before: the
    /// signal is blocked while its handler runs, so the raised one arrives
    /// with the default action on return.
    extern "C" fn forward(signal: libc::c_int) {
        for slot in &ACTIVE {
            let pgid = slot.load(Ordering::SeqCst);
            if pgid > 0 {
                // SAFETY: kill is async-signal-safe and touches no memory.
                unsafe { libc::kill(-pgid, signal) };
            }
        }
        // SAFETY: signal and raise are async-signal-safe.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }

    fn install_forwarding() {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            for signal in TERMINAL_SIGNALS {
                // SAFETY: both structs are valid for the call, and `forward`
                // only makes async-signal-safe calls. A signal that is
                // ignored (nohup) stays ignored.
                unsafe {
                    let mut old: libc::sigaction = std::mem::zeroed();
                    if libc::sigaction(signal, std::ptr::null(), &mut old) != 0
                        || old.sa_sigaction != libc::SIG_DFL
                    {
                        continue;
                    }
                    let mut new: libc::sigaction = std::mem::zeroed();
                    new.sa_sigaction = forward as extern "C" fn(libc::c_int) as usize;
                    new.sa_flags = libc::SA_RESTART;
                    libc::sigemptyset(&mut new.sa_mask);
                    libc::sigaction(signal, &new, std::ptr::null_mut());
                }
            }
        });
    }

    pub struct ProcGroup {
        pgid: i32,
        slot: Option<&'static AtomicI32>,
    }

    impl ProcGroup {
        /// Make `cmd` start its child as the leader of a new group.
        pub fn prepare(cmd: &mut Command) {
            install_forwarding();
            cmd.process_group(0);
        }

        /// The group of a child that a [`prepare`](Self::prepare)d command
        /// started.
        pub fn of(child: &Child) -> ProcGroup {
            let pgid = child.id() as i32;
            let slot = ACTIVE.iter().find(|slot| {
                slot.compare_exchange(0, pgid, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            });
            ProcGroup { pgid, slot }
        }

        /// Kill every process of the group. Call it before the child is
        /// reaped: until then its pid, which is the group id, is not reused.
        pub fn kill(&self) {
            // SAFETY: a plain system call with no pointers.
            unsafe { libc::kill(-self.pgid, libc::SIGKILL) };
        }
    }

    impl Drop for ProcGroup {
        fn drop(&mut self) {
            if let Some(slot) = self.slot {
                slot.store(0, Ordering::SeqCst);
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };

    /// `None` when the job could not be made: a timeout then kills the
    /// direct child only.
    pub struct ProcGroup(Option<OwnedHandle>);

    impl ProcGroup {
        pub fn prepare(_cmd: &mut Command) {}

        /// Put a child that has just started into a job of its own. What it
        /// starts from then on is in the job too. The job has no
        /// kill-on-close limit, so closing it stops nothing.
        pub fn of(child: &Child) -> ProcGroup {
            // SAFETY: the job handle is new and owned here, and the process
            // handle is valid while `child` is borrowed.
            let job = unsafe {
                CreateJobObjectW(None, None).ok().and_then(|job| {
                    let owned = OwnedHandle::from_raw_handle(job.0);
                    AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))
                        .ok()
                        .map(|()| owned)
                })
            };
            ProcGroup(job)
        }

        /// Kill every process of the job.
        pub fn kill(&self) {
            if let Some(job) = &self.0 {
                // SAFETY: the handle is open while `self` lives.
                let _ = unsafe { TerminateJobObject(HANDLE(job.as_raw_handle()), 1) };
            }
        }
    }
}
