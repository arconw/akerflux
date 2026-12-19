use std::mem::{size_of, zeroed};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

/// Trust the local OS account and verify that the connection did not come
/// from an Akerflux-hosted process before granting independent agent access.
pub(super) fn verified_independent(stream: &UnixStream) -> bool {
    let uid = unsafe { libc::geteuid() };
    let Some((mut pid, peer_uid)) = peer_credentials(stream) else {
        return false;
    };
    if peer_uid != uid {
        return false;
    }
    let host = std::process::id() as libc::pid_t;
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    for level in 0..256 {
        if pid <= 1 {
            return true;
        }
        let Some((parent, process_uid)) = process_parent(pid) else {
            return false;
        };
        if process_uid != uid {
            return true;
        }
        if level > 0 && (pid == host || process_executable(pid).as_ref() == Some(&executable)) {
            return false;
        }
        if parent == pid {
            return false;
        }
        pid = parent;
    }
    false
}

#[cfg(target_os = "linux")]
fn peer_credentials(stream: &UnixStream) -> Option<(libc::pid_t, libc::uid_t)> {
    // SO_PEERCRED provides credentials recorded by the kernel on connect.
    let mut credentials: libc::ucred = unsafe { zeroed() };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    (result == 0 && credentials.pid > 0).then_some((credentials.pid, credentials.uid))
}

#[cfg(target_os = "linux")]
fn process_parent(pid: libc::pid_t) -> Option<(libc::pid_t, libc::uid_t)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let parent = status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:"))?
        .trim()
        .parse()
        .ok()?;
    let effective_uid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some((parent, effective_uid))
}

#[cfg(target_os = "linux")]
fn process_executable(pid: libc::pid_t) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(target_os = "macos")]
fn peer_credentials(stream: &UnixStream) -> Option<(libc::pid_t, libc::uid_t)> {
    let (mut uid, mut gid, mut pid) = (0, 0, 0);
    let fd = stream.as_raw_fd();
    let mut length = size_of::<libc::pid_t>() as libc::socklen_t;
    let result = unsafe {
        if libc::getpeereid(fd, &mut uid, &mut gid) != 0 {
            return None;
        }
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut length,
        )
    };
    (result == 0 && pid > 0).then_some((pid, uid))
}

#[cfg(target_os = "macos")]
fn process_parent(pid: libc::pid_t) -> Option<(libc::pid_t, libc::uid_t)> {
    let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let result = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (result == size).then_some((info.pbi_ppid as libc::pid_t, info.pbi_uid))
}

#[cfg(target_os = "macos")]
fn process_executable(pid: libc::pid_t) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let size = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    (size > 0).then(|| {
        let end = path
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(path.len());
        std::ffi::OsStr::from_bytes(&path[..end]).into()
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn peer_credentials(_: &UnixStream) -> Option<(libc::pid_t, libc::uid_t)> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_parent(_: libc::pid_t) -> Option<(libc::pid_t, libc::uid_t)> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_executable(_: libc::pid_t) -> Option<PathBuf> {
    None
}
