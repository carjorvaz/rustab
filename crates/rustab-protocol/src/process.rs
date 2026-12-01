use crate::ids::MediatorPid;

#[cfg(unix)]
pub fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

pub fn current_pid() -> MediatorPid {
    MediatorPid::new(std::process::id()).expect("current process pid is non-zero")
}

pub fn is_pid_alive(pid: MediatorPid) -> bool {
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid.get()) else {
            return false;
        };

        let rc = unsafe { libc::kill(raw_pid, 0) };
        if rc == 0 {
            return true;
        }
        matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        )
    }

    #[cfg(not(unix))]
    {
        pid.get() == std::process::id()
    }
}
