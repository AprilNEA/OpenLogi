//! Linux camera-use provider: V4L2 open-node tracking.
//!
//! V4L2 exposes no "is streaming" query, but a capture client holds its
//! `/dev/videoN` node open for the whole session, whether it talks to the
//! device directly or through PipeWire. Scanning `/proc/*/fd` for those nodes
//! is the signal `fuser` and `lsof` report: it needs no camera open and works
//! for every V4L2 camera on the host. Any node counts, including metadata and
//! loopback ones; a process holding one open is treated as camera use, even
//! when it is only probing the node or has stalled in an ioctl.

use std::fs;
use std::io;
use std::path::Path;

/// Whether another process holds a V4L2 node open.
pub(super) fn camera_in_use() -> io::Result<bool> {
    camera_node_open_in(Path::new("/proc"))
}

/// [`camera_in_use`] over `proc_root`, for tests.
fn camera_node_open_in(proc_root: &Path) -> io::Result<bool> {
    let entries = fs::read_dir(proc_root)?;
    let own_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if pid == own_pid {
            continue;
        }
        // A process can exit between the directory read and this open, and
        // another user's fds may be hidden; neither says anything about
        // camera use.
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(target) = fs::read_link(fd.path()) else {
                continue;
            };
            if is_camera_node(&target) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether `path` is a V4L2 device node, `/dev/video<N>`.
fn is_camera_node(path: &Path) -> bool {
    path.to_str()
        .and_then(|path| path.strip_prefix("/dev/video"))
        .is_some_and(|index| !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn proc_with_fd(root: &Path, pid: u32, fd: u32, target: &str) {
        let dir = root.join(pid.to_string()).join("fd");
        fs::create_dir_all(&dir).expect("fake fd directory");
        symlink(target, dir.join(fd.to_string())).expect("fake fd symlink");
    }

    #[test]
    fn a_camera_node_open_in_another_process_is_camera_use() {
        let tmp = tempfile::tempdir().expect("tempdir");
        proc_with_fd(tmp.path(), u32::MAX, 7, "/dev/video2");
        assert!(camera_node_open_in(tmp.path()).expect("scan"));
    }

    #[test]
    fn non_camera_fds_and_non_numeric_entries_are_ignored() {
        let tmp = tempfile::tempdir().expect("tempdir");
        proc_with_fd(tmp.path(), u32::MAX, 0, "/dev/null");
        proc_with_fd(tmp.path(), u32::MAX, 1, "/dev/snd/pcmC0D0c");
        proc_with_fd(tmp.path(), u32::MAX, 2, "/dev/video-dec0");
        proc_with_fd(tmp.path(), u32::MAX, 3, "/dev/video");
        fs::create_dir_all(tmp.path().join("self/fd")).expect("non-numeric proc entry");
        symlink("/dev/video0", tmp.path().join("self/fd/3")).expect("fake fd");
        assert!(!camera_node_open_in(tmp.path()).expect("scan"));
    }

    #[test]
    fn a_non_utf8_fd_target_is_not_camera_use() {
        use std::os::unix::ffi::OsStringExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join(u32::MAX.to_string()).join("fd");
        fs::create_dir_all(&dir).expect("fake fd directory");
        let target = std::ffi::OsString::from_vec(vec![b'/', b'd', b'e', b'v', b'/', 0xff]);
        symlink(target, dir.join("7")).expect("fake fd symlink");
        assert!(!camera_node_open_in(tmp.path()).expect("scan"));
    }

    #[test]
    fn our_own_process_is_not_camera_use() {
        let tmp = tempfile::tempdir().expect("tempdir");
        proc_with_fd(tmp.path(), std::process::id(), 7, "/dev/video0");
        assert!(!camera_node_open_in(tmp.path()).expect("scan"));
    }

    #[test]
    fn a_missing_proc_root_is_an_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("absent");
        let error = camera_node_open_in(&missing).expect_err("missing proc");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
